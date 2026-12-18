use glycin::{Frame, Image};
use gtk::{gdk, glib, glib::clone, graphene, prelude::*, subclass::prelude::*};
use tracing::error;

use crate::{
    prelude::*,
    spawn,
    utils::{CountedRef, File},
};

mod imp {
    use std::cell::{OnceCell, RefCell};

    use super::*;

    #[derive(Default)]
    pub struct AnimatedImagePaintable {
        /// The image decoder.
        decoder: OnceCell<Image>,
        /// The file of the image.
        ///
        /// We need to keep a strong reference to the temporary file or it will
        /// be destroyed.
        file: OnceCell<File>,
        /// The current frame that is displayed.
        pub(super) current_frame: RefCell<Option<Frame>>,
        /// The next frame of the animation, if any.
        next_frame: RefCell<Option<Frame>>,
        /// The task loading the next frame, if any.
        ///
        /// The decoder does not support concurrent requests, so we must not
        /// request a new frame while this task is running.
        next_frame_task: RefCell<Option<glib::JoinHandle<()>>>,
        /// The source ID of the timeout to load the next frame, if any.
        timeout_source_id: RefCell<Option<glib::SourceId>>,
        /// The counted reference for the animation.
        ///
        /// When the count is 0, the animation is paused.
        animation_ref: OnceCell<CountedRef>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AnimatedImagePaintable {
        const NAME: &'static str = "AnimatedImagePaintable";
        type Type = super::AnimatedImagePaintable;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for AnimatedImagePaintable {}

    impl PaintableImpl for AnimatedImagePaintable {
        fn intrinsic_height(&self) -> i32 {
            self.current_frame
                .borrow()
                .as_ref()
                .map_or_else(|| self.decoder().height(), glycin::Frame::height)
                .try_into()
                .unwrap_or(i32::MAX)
        }

        fn intrinsic_width(&self) -> i32 {
            self.current_frame
                .borrow()
                .as_ref()
                .map_or_else(|| self.decoder().width(), glycin::Frame::width)
                .try_into()
                .unwrap_or(i32::MAX)
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            if let Some(frame) = &*self.current_frame.borrow() {
                frame.texture().snapshot(snapshot, width, height);
            } else {
                let snapshot = snapshot.downcast_ref::<gtk::Snapshot>().unwrap();
                snapshot.append_color(
                    &gdk::RGBA::BLACK,
                    &graphene::Rect::new(0., 0., width as f32, height as f32),
                );
            }
        }

        fn flags(&self) -> gdk::PaintableFlags {
            gdk::PaintableFlags::STATIC_SIZE
        }

        fn current_image(&self) -> gdk::Paintable {
            let snapshot = gtk::Snapshot::new();
            self.snapshot(
                snapshot.upcast_ref(),
                self.intrinsic_width().into(),
                self.intrinsic_height().into(),
            );

            snapshot
                .to_paintable(None)
                .expect("snapshot should always work")
        }
    }

    impl AnimatedImagePaintable {
        /// The image decoder.
        fn decoder(&self) -> &Image {
            self.decoder.get().expect("decoder should be initialized")
        }

        /// Initialize the image.
        pub(super) fn init(&self, decoder: Image, first_frame: Frame, file: Option<File>) {
            self.decoder
                .set(decoder)
                .expect("decoder should be uninitialized");
            self.current_frame.replace(Some(first_frame));

            if let Some(file) = file {
                self.file.set(file).expect("file should be uninitialized");
            }

            self.update_animation();
        }

        /// Show the next frame of the animation.
        fn show_next_frame(&self) {
            // Drop the timeout source ID so we know we are not waiting for it.
            self.timeout_source_id.take();

            let Some(next_frame) = self.next_frame.take() else {
                // Wait for the next frame to be loaded.
                return;
            };

            self.current_frame.replace(Some(next_frame));

            // Invalidate the contents so that the new frame will be rendered.
            self.obj().invalidate_contents();

            self.update_animation();
        }

        /// The counted reference of the animation.
        pub(super) fn animation_ref(&self) -> &CountedRef {
            self.animation_ref.get_or_init(|| {
                CountedRef::new(
                    clone!(
                        #[weak(rename_to = imp)]
                        self,
                        move || {
                            imp.update_animation();
                        }
                    ),
                    clone!(
                        #[weak(rename_to = imp)]
                        self,
                        move || {
                            imp.update_animation();
                        }
                    ),
                )
            })
        }

        /// Prepare the next frame of the animation or stop the animation,
        /// depending on the refcount.
        fn update_animation(&self) {
            if self.animation_ref().count() == 0 {
                // We should not animate, remove the timeout if it exists.
                //
                // Do not abort the task loading the next frame: dropping a
                // frame request cancels the decoder, so the following requests
                // would fail. The frame will be ready when the animation
                // resumes.
                if let Some(source) = self.timeout_source_id.take() {
                    source.remove();
                }
                return;
            } else if self.timeout_source_id.borrow().is_some() {
                // We are already waiting for the next update.
                return;
            }

            let Some(delay) = self
                .current_frame
                .borrow()
                .as_ref()
                .and_then(GlycinFrameExt::delay_duration)
            else {
                return;
            };

            // Set the timeout to update the animation.
            let source_id = glib::timeout_add_local_once(
                delay,
                clone!(
                    #[weak(rename_to = imp)]
                    self,
                    move || {
                        imp.show_next_frame();
                    }
                ),
            );
            self.timeout_source_id.replace(Some(source_id));

            if self.next_frame.borrow().is_some() || self.next_frame_task.borrow().is_some() {
                return;
            }

            let task = spawn!(clone!(
                #[weak(rename_to = imp)]
                self,
                async move {
                    imp.load_next_frame_inner().await;
                }
            ));
            self.next_frame_task.replace(Some(task));
        }

        async fn load_next_frame_inner(&self) {
            let result = self.decoder().next_frame_future().await;
            self.next_frame_task.take();

            match result {
                Ok(next_frame) => {
                    self.next_frame.replace(Some(next_frame));

                    // In case loading the frame took longer than the delay
                    // between frames. Do not advance if the animation was
                    // paused in the meantime.
                    if self.timeout_source_id.borrow().is_none() && self.animation_ref().count() > 0
                    {
                        self.show_next_frame();
                    }
                }
                Err(error) => {
                    error!("Failed to load next frame: {error}");
                    // Do nothing, the animation will stop.
                }
            }
        }
    }
}

glib::wrapper! {
    /// A paintable to display an animated image.
    pub struct AnimatedImagePaintable(ObjectSubclass<imp::AnimatedImagePaintable>)
        @implements gdk::Paintable;
}

impl AnimatedImagePaintable {
    /// Construct an `AnimatedImagePaintable` with the given  decoder, first
    /// frame, and the file containing the image, if any.
    pub(crate) fn new(decoder: Image, first_frame: Frame, file: Option<File>) -> Self {
        let obj = glib::Object::new::<Self>();

        obj.imp().init(decoder, first_frame, file);

        obj
    }

    /// Get the current `GdkTexture` of this paintable, if any.
    pub(crate) fn current_texture(&self) -> Option<gdk::Texture> {
        Some(self.imp().current_frame.borrow().as_ref()?.texture())
    }

    /// Get an animation ref.
    pub(crate) fn animation_ref(&self) -> CountedRef {
        self.imp().animation_ref().clone()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gtk::{glib, prelude::*};

    use super::AnimatedImagePaintable;
    use crate::utils::{
        media::image::ImageRequestQueue,
        tests::{animated_image_file, wait_for_new_frames, wait_until},
    };

    /// Load the animated image used in the tests.
    async fn load_animated_paintable() -> AnimatedImagePaintable {
        ImageRequestQueue::add_file_request(animated_image_file().into(), None)
            .await
            .expect("image should load")
            .downcast()
            .expect("image should be animated")
    }

    /// Animating the paintable for several viewers at once must work, like
    /// when several widgets present the same image.
    #[gtk::test]
    async fn animate_for_several_viewers() {
        let paintable = load_animated_paintable().await;

        let _first_animation_ref = paintable.animation_ref();
        let _second_animation_ref = paintable.animation_ref();

        wait_for_new_frames(paintable.upcast_ref(), 2).await;
    }

    /// Restarting the animation while the next frame is loading must not
    /// request another frame, because the decoder does not support concurrent
    /// frame requests.
    #[gtk::test]
    async fn restart_animation_while_loading_frame() {
        let paintable = load_animated_paintable().await;
        let animation_ref = paintable.animation_ref();
        drop(animation_ref);
        let animation_ref = paintable.animation_ref();

        wait_for_new_frames(paintable.upcast_ref(), 2).await;
        let weak_paintable = paintable.downgrade();
        drop(animation_ref);
        drop(paintable);

        wait_until(
            || weak_paintable.upgrade().is_none(),
            "all frame requests should complete and the paintable should be freed",
        )
        .await;
    }

    /// Pausing the animation while the decoder is loading the next frame must
    /// not cancel the request, because cancelling it would cancel the decoder
    /// and the animation would stop.
    #[gtk::test]
    async fn pause_animation_while_decoding_frame() {
        let paintable = load_animated_paintable().await;
        let animation_ref = paintable.animation_ref();
        glib::timeout_future(Duration::ZERO).await;
        drop(animation_ref);
        let _animation_ref = paintable.animation_ref();

        wait_for_new_frames(paintable.upcast_ref(), 2).await;
    }
}
