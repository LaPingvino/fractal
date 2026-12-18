//! Collection of test helpers.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::{gdk, gio, glib, prelude::*};
use tracing::debug;

use crate::config::tests::BUILD_DIR;

/// Load all the `GResource` files of the application.
///
/// For this to work, meson must be used to generate those files first, this is
/// the default behavior with the `cargo-test` target.
pub(crate) fn load_gresources() {
    let gresource_files = &[
        "data/resources/resources.gresource",
        "src/ui-resources.gresource",
    ];

    for file in gresource_files {
        let path = format!("{BUILD_DIR}/{file}");
        debug!(path, "Loading gresource file");

        let resource = gio::Resource::load(path).expect("Could not load gresource file");
        gio::resources_register(&resource);
    }
}

/// An animated GIF.
///
/// It has 3 frames that are each shown for 400 ms, and it loops forever.
pub(crate) fn animated_image_file() -> gio::File {
    gio::File::for_path(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/utils/tests/rgb.gif"
    ))
}

/// Wait until the given condition is true, while running the main loop.
///
/// Panics with the given message if it takes longer than 10 seconds.
pub(crate) async fn wait_until(condition: impl Fn() -> bool, message: &str) {
    const TIMEOUT: Duration = Duration::from_secs(10);

    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "{message}");
        glib::timeout_future(Duration::from_millis(50)).await;
    }
}

/// Wait until the given paintable has shown the given number of new frames.
///
/// Panics if it takes longer than 10 seconds.
pub(crate) async fn wait_for_new_frames(paintable: &gdk::Paintable, count: usize) {
    let new_frames = Rc::new(Cell::new(0));
    let handler = paintable.connect_invalidate_contents({
        let new_frames = new_frames.clone();
        move |_| new_frames.set(new_frames.get() + 1)
    });

    wait_until(
        || new_frames.get() >= count,
        &format!("paintable should show {count} new frames"),
    )
    .await;

    paintable.disconnect(handler);
}
