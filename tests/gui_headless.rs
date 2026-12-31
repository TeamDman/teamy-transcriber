use facet::Facet;
use std::process::Command;
use std::process::Output;

fn check(extra: &[&str]) -> Output {
    let exe = env!("CARGO_BIN_EXE_teamy-transcriber");
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0)
    };
    // An executable is not a directory. Opening settings, a cache or a
    // Studio lock beneath these roots would fail rather than touch real data.
    cmd.env("TEAMY_TRANSCRIBER_HOME_DIR", exe)
        .env("TEAMY_TRANSCRIBER_CACHE_DIR", exe)
        // Fail closed before either native launcher if flag routing regresses.
        .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "not-a-device")
        .args(["--output-format", "json", "gui", "--headless"])
        .args(extra)
        .output()
        .expect("run virtual Studio")
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "deserializes headless check report containing independent boolean invariants"
)]
#[derive(Facet)]
struct Report {
    display: String,
    view: String,
    frames: u32,
    words_visible: bool,
    ipa_before_toggle: bool,
    ipa_after_toggle: bool,
    documents: usize,
    original_preserved: bool,
    sharing_armed: bool,
    pending_batches: usize,
}

#[test]
fn virtual_studio_exercises_live_and_keeps_sharing_disabled() {
    let first = check(&[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let report: Report = facet_json::from_slice(&first.stdout).expect("semantic Studio result");
    assert_eq!(report.display, "headless");
    assert_eq!(report.view, "live");
    assert!((1..=24).contains(&report.frames));
    assert!(report.words_visible && report.ipa_before_toggle && !report.ipa_after_toggle);
    assert_eq!(report.documents, 2);
    assert!(report.original_preserved);
    assert!(!report.sharing_armed);
    assert_eq!(report.pending_batches, 0);
    let second = check(&["--no-capture"]);
    assert!(second.status.success());
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn screenshots_render_two_layouts_without_overwriting_an_existing_capture() -> eyre::Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = temp.path().join("frames");
    let args = ["--screenshots", folder.to_str().unwrap()];
    let result = check(&args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report = String::from_utf8(result.stdout)?;
    for (scale, expected) in [("1x", (1200, 745)), ("1.5x", (1065, 825))] {
        for label in [
            "hotkeys",
            "event-log",
            "settings",
            "models",
            #[cfg(feature = "tinyasr-cpu")]
            "draft",
            "live",
            "appendix",
            "history",
            "session",
            "editor",
            "prune",
            "recovery",
        ] {
            let name = format!("{label}-{scale}.png");
            assert!(report.contains(&name));
            let size = image::image_dimensions(folder.join(&name))?;
            if label == "editor" {
                assert!(size.0 > 300 && size.1 > 180);
            } else {
                assert_eq!(size, expected);
            }
        }
    }
    for (scale, size, margin) in [
        ("1x", (488, 234), 10),
        ("1.25x", (610, 293), 12),
        ("1.5x", (732, 351), 15),
    ] {
        let name = format!("dictation-{scale}.png");
        assert!(report.contains(&name));
        let frame = image::open(folder.join(name))?.to_rgba8();
        assert_eq!(frame.dimensions(), size);
        let waiting = format!("dictation-starting-{scale}.png");
        assert!(report.contains(&waiting));
        let startup = image::open(folder.join(waiting))?.to_rgba8();
        assert_eq!(startup.dimensions(), size);
        assert_ne!(frame, startup);
        let (width, height) = size;
        // The shadow must start at the stroke, including around the corners.
        // Scan from the outside through the first solid border pixel.
        for x in 0..width {
            let mut previous = 0;
            for y in 0..height / 2 {
                let top = frame.get_pixel(x, y);
                let bottom = frame.get_pixel(x, height - 1 - y);
                assert_eq!(top, bottom, "asymmetric edge at {scale} ({x}, {y})");
                assert!(top[3] >= previous, "detached shadow at {scale} ({x}, {y})");
                if top[3] >= 215 {
                    break;
                }
                previous = top[3];
            }
            assert_eq!(frame.get_pixel(x, 0)[3], 0, "clipped shadow at {scale}");
        }
        let adjacent = frame.get_pixel(width / 2, height - margin);
        assert_eq!(&adjacent.0[..3], &[0, 0, 0]);
        assert!((1..=88).contains(&adjacent[3]));
    }
    let first = folder.join("live-1x.png");
    std::fs::write(&first, b"keep this file")?;
    assert!(!check(&args).status.success());
    assert_eq!(std::fs::read(first)?, b"keep this file");
    Ok(())
}

#[test]
fn headless_rejects_the_native_vulkan_backend() {
    let invalid = check(&["--legacy-vulkan"]);
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("--headless requires the egui Studio")
    );
}

#[test]
fn preview_theme_requires_synthetic_screenshots() {
    let invalid = check(&["--preview-theme", "light"]);
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr)
            .contains("--preview-theme requires --headless --screenshots")
    );
}

#[test]
fn studio_theme_cli_round_trips_and_rejects_bad_preferences() -> eyre::Result<()> {
    #[derive(Facet)]
    struct ThemeReport {
        theme: String,
        minimize_to_tray: bool,
        #[cfg(feature = "dot")]
        send_phonemes: bool,
        #[cfg(feature = "dot")]
        dot_text_mode: String,
    }
    let temp = tempfile::tempdir()?;
    let prefs = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teamy-transcriber"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::System::Threading::CREATE_NO_WINDOW;
            cmd.creation_flags(CREATE_NO_WINDOW.0)
        };
        cmd.env("TEAMY_TRANSCRIBER_HOME_DIR", temp.path().join("home"))
            .env("TEAMY_TRANSCRIBER_CACHE_DIR", temp.path().join("cache"))
            .env("TEAMY_TRANSCRIBER_CUDA_DEVICE", "not-a-device")
            .args(["--output-format", "json", "studio-preferences"])
            .args(args)
            .output()
    };
    let read = || -> eyre::Result<ThemeReport> {
        let result = prefs(&[])?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(facet_json::from_slice(&result.stdout)?)
    };
    assert_eq!(read()?.theme, "system");
    assert_eq!(
        prefs(&["--dot-text-mode", "ipa-only"])?.status.success(),
        cfg!(feature = "dot")
    );
    #[cfg(feature = "dot")]
    let ipa_only = read()?;
    #[cfg(feature = "dot")]
    assert!(ipa_only.send_phonemes && ipa_only.dot_text_mode == "ipa-only");
    assert_eq!(
        prefs(&["--send-phonemes", "off"])?.status.success(),
        cfg!(feature = "dot")
    );
    for theme in ["light", "dark", "system"] {
        let changed = prefs(&["--theme", theme])?;
        assert!(
            changed.status.success(),
            "{}",
            String::from_utf8_lossy(&changed.stderr)
        );
        let saved = read()?;
        assert_eq!(saved.theme, theme);
        assert!(saved.minimize_to_tray);
        #[cfg(feature = "dot")]
        assert!(!saved.send_phonemes && saved.dot_text_mode == "words");
        assert!(prefs(&["--minimize-to-tray", "off"])?.status.success());
        let partial = read()?;
        assert!(!partial.minimize_to_tray);
        #[cfg(feature = "dot")]
        assert!(!partial.send_phonemes && partial.dot_text_mode == "words");
        assert_eq!(partial.theme, theme);
        assert!(prefs(&["--minimize-to-tray", "default"])?.status.success());
        assert!(!prefs(&["--theme", "invalid"])?.status.success());
        assert_eq!(read()?.theme, theme);
    }
    Ok(())
}
