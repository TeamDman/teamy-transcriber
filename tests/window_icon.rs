#![cfg(windows)]

use std::path::Path;
use teamy_transcriber::ui_egui::window_icon;

#[test]
#[ignore = "native Windows icon extraction uses GDI and the desktop device context"]
fn loads_embedded_executable_icon_from_built_binary() {
    let exe_path = Path::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
    let icon = window_icon::load_from_executable(exe_path)
        .expect("teamy-transcriber.exe should embed icon resource 1");

    assert_eq!((icon.width, icon.height), (256, 256));
    assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    assert!(
        icon.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
        "icon must contain visible non-transparent pixels"
    );
    assert!(
        icon.rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 0),
        "rounded icon corners should remain transparent"
    );
}
