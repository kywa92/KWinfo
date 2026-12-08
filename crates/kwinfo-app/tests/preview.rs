//! Renders the whole application window headlessly and writes PNGs to the workspace's
//! `target/preview/`, for looking at the UI without a display. Not a regression test:
//! the mock values move, so the pictures are never identical between runs. kittest's
//! accessibility check runs before every picture, so each one also proves that every
//! control on screen has an accessible name.
//!
//! ```bash
//! cargo test -p kwinfo-app --test preview -- --ignored
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{Key, Modifiers, Role};
use egui_kittest::kittest::Queryable as _;
use egui_kittest::{Harness, SnapshotOptions};
use kwinfo_app::app::{KwinfoApp, MainView, Startup};
use kwinfo_app::settings::SettingsTab;
use kwinfo_app::theme::ThemeMode;
use kwinfo_core::config::GraphEntry;
use kwinfo_core::{BackendChoice, ChannelId, Config, DeviceId, Rgb};

fn out_dir() -> PathBuf {
    // The workspace `target/` directory, whatever the test's working directory is.
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/preview")
}

fn app(choice: BackendChoice, mode: ThemeMode, config: Config) -> Harness<'static, KwinfoApp> {
    app_sized(
        choice,
        mode,
        config,
        egui::vec2(780.0, 720.0),
        Duration::from_millis(400),
    )
}

/// `app`, in a window of `size`, after letting the sampler run for `run`.
fn app_sized(
    choice: BackendChoice,
    mode: ThemeMode,
    config: Config,
    size: egui::Vec2,
    run: Duration,
) -> Harness<'static, KwinfoApp> {
    let mut harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(move |cc| {
            KwinfoApp::new(
                cc,
                Startup {
                    config,
                    interval_ms: Some(100),
                    theme: Some(mode),
                    ..Startup::in_memory(choice)
                },
            )
        });
    // Let the sampler publish a few ticks so the table has values and statistics.
    std::thread::sleep(run);
    harness.run_steps(6);
    harness
}

fn write(harness: &mut Harness<'_, KwinfoApp>, name: &str) {
    let out = out_dir();
    for suffix in ["png", "new.png"] {
        let _ = std::fs::remove_file(out.join(format!("{name}.{suffix}")));
    }
    // With no baseline, kittest writes `{name}.new.png` and reports a missing snapshot;
    // that file is the picture we want. The accessibility check runs first.
    let _ = harness.try_snapshot_options(name, &SnapshotOptions::default().output_path(&out));
    let written = ["png", "new.png"]
        .iter()
        .any(|suffix| out.join(format!("{name}.{suffix}")).exists());
    assert!(
        written,
        "preview image was not written to {}",
        out.display()
    );
}

/// Some of everything: hidden rows shown greyed, renamed and recoloured sensors,
/// disabled monitoring for a sensor and a device, collapsed groups.
fn customised() -> Config {
    let mut config = Config::default();
    let id = |raw: &str| ChannelId::from_raw(raw);
    config.general.show_hidden = true;
    for hidden in [
        "cpu:mock/temp.core1",
        "cpu:mock/temp.core3",
        "cpu:mock/usage.max",
    ] {
        config.update_channel(&id(hidden), |c| c.hidden = true);
    }
    config.update_channel(&id("cpu:mock/temp.package"), |c| {
        c.label = Some("CPU Die (renamed)".into());
    });
    config.update_channel(&id("cpu:mock/temp.coremax"), |c| {
        c.color = Some(Rgb::new(0xff, 0x8c, 0x00));
    });
    config.update_channel(&id("cpu:mock/power.gt"), |c| c.disabled = true);
    let cpu = DeviceId::new("cpu:mock");
    config.set_group_collapsed(&cpu, "Core Usage", true);
    config.update_device(&DeviceId::new("hwmon:mock:nct6793d"), |d| {
        d.disabled = true;
        d.collapsed = true;
    });
    // An alert in progress (Core #4 is always above 1 °C) and one waiting, sensors
    // marked for the log, and one in the tray.
    config.update_channel(&id("cpu:mock/temp.core4"), |c| {
        c.alert = Some(kwinfo_core::config::AlertSettings {
            above: Some(1.0),
            below: None,
            notify: true,
        });
    });
    config.update_channel(&id("cpu:mock/power.package"), |c| {
        c.alert = Some(kwinfo_core::config::AlertSettings {
            above: Some(95.0),
            below: None,
            notify: false,
        });
        c.log = true;
        c.tray = true;
    });
    config.update_channel(&id("cpu:mock/usage.total"), |c| c.log = true);
    config
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_dark() {
    let mut harness = app(BackendChoice::Mock, ThemeMode::Dark, Config::default());
    write(&mut harness, "app_dark");
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_light() {
    let mut harness = app(BackendChoice::Mock, ThemeMode::Light, Config::default());
    write(&mut harness, "app_light");
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_customised() {
    for (mode, name) in [
        (ThemeMode::Dark, "app_customised_dark"),
        (ThemeMode::Light, "app_customised_light"),
    ] {
        let mut harness = app(BackendChoice::Mock, mode, customised());
        assert!(
            harness
                .state()
                .window_title()
                .contains("[3 value(s) hidden]"),
            "{}",
            harness.state().window_title()
        );
        write(&mut harness, name);
    }
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_settings() {
    let tabs = [
        (SettingsTab::General, "general"),
        (SettingsTab::Columns, "columns"),
        (SettingsTab::Hidden, "hidden"),
        (SettingsTab::Logging, "logging"),
        (SettingsTab::Alerts, "alerts"),
    ];
    for (mode, theme) in [(ThemeMode::Dark, "dark"), (ThemeMode::Light, "light")] {
        for (tab, tab_name) in tabs {
            let mut harness = app(BackendChoice::Mock, mode, customised());
            harness.state_mut().set_settings_open(true);
            harness.state_mut().set_settings_tab(tab);
            harness.run_steps(4);
            write(&mut harness, &format!("app_settings_{tab_name}_{theme}"));
        }
    }
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_context_menu() {
    for (mode, name) in [
        (ThemeMode::Dark, "app_menu_dark"),
        (ThemeMode::Light, "app_menu_light"),
    ] {
        let mut harness = app(BackendChoice::Mock, mode, Config::default());
        harness.get_by_label("Core #2").click_secondary();
        harness.run_steps(4);
        harness.get_by_label("Custom colour").hover();
        harness.run_steps(4);
        write(&mut harness, name);
    }
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_filter() {
    let mut harness = app(BackendChoice::Mock, ThemeMode::Dark, Config::default());
    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run_steps(3);
    harness
        .get_by_role_and_label(Role::TextInput, "Filter")
        .type_text("clock");
    harness.run_steps(4);
    write(&mut harness, "app_filter_dark");
}

/// Switches to the Services view and lets its first polls arrive.
fn show_services(harness: &mut Harness<'_, KwinfoApp>) {
    harness.state_mut().set_view(MainView::Services);
    harness.run_steps(2);
    std::thread::sleep(Duration::from_millis(400));
    harness.run_steps(6);
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_services() {
    let mut config = Config::default();
    config.services.set_pinned("system:jellyfin.service", true);
    for (mode, name) in [
        (ThemeMode::Dark, "app_services_dark"),
        (ThemeMode::Light, "app_services_light"),
    ] {
        let mut harness = app(BackendChoice::Mock, mode, config.clone());
        show_services(&mut harness);
        write(&mut harness, name);
    }
}

/// Switches to the Video view and lets a few polls arrive, for the trends.
fn show_video(harness: &mut Harness<'_, KwinfoApp>, polls: u32) {
    harness.state_mut().set_view(MainView::Video);
    harness.run_steps(2);
    for _ in 0..polls {
        std::thread::sleep(Duration::from_millis(400));
        harness.run_steps(4);
    }
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_video() {
    for (mode, name) in [
        (ThemeMode::Dark, "app_video_dark"),
        (ThemeMode::Light, "app_video_light"),
    ] {
        let mut harness = app_sized(
            BackendChoice::Mock,
            mode,
            Config::default(),
            egui::vec2(780.0, 720.0),
            Duration::from_millis(400),
        );
        show_video(&mut harness, 6);
        write(&mut harness, name);
    }
    // A process's tooltip: how it works, its engines, its session so far.
    let mut harness = app(BackendChoice::Mock, ThemeMode::Dark, Config::default());
    show_video(&mut harness, 2);
    harness.get_by_label("HandBrakeCLI (Terminal)").hover();
    harness.run_steps(6);
    write(&mut harness, "app_video_tooltip_dark");
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_780m() {
    // The real Linux backends reading the synthetic Radeon 780M laptop: amdgpu's
    // sensors, the firmware's core and video engine load and clocks. The captured
    // files do not change, so no process is working on video.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-780m");
    let mut harness = app(
        BackendChoice::Replay(fixture),
        ThemeMode::Dark,
        Config::default(),
    );
    write(&mut harness, "app_780m_dark");
    show_video(&mut harness, 2);
    write(&mut harness, "app_780m_video_dark");
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_x1carbon() {
    // The real Linux backends and the services reading the synthetic X1 Carbon fixture:
    // ThinkPad and ACPI temperatures, systemd units and i915 GPU clients. The captured
    // files do not change, so CPU and GPU load stay at zero.
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-x1carbon");
    let mut harness = app(
        BackendChoice::Replay(fixture),
        ThemeMode::Dark,
        Config::default(),
    );
    write(&mut harness, "app_x1carbon_dark");
    show_services(&mut harness);
    write(&mut harness, "app_x1carbon_services_dark");
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_replay() {
    // The real Linux backends reading the synthetic i7-8700K fixture.
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-8700k");
    let mut harness = app(
        BackendChoice::Replay(fixture),
        ThemeMode::Dark,
        Config::default(),
    );
    write(&mut harness, "app_replay_dark");
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_dialogs() {
    for (mode, theme) in [(ThemeMode::Dark, "dark"), (ThemeMode::Light, "light")] {
        let mut harness = app(BackendChoice::Mock, mode, Config::default());
        harness.get_by_label("Core #2").click_secondary();
        harness.run_steps(3);
        harness.get_by_label("Custom colour").hover();
        harness.run_steps(3);
        harness.get_by_label("Other colour…").click();
        harness.run_steps(4);
        write(&mut harness, &format!("app_colour_dialog_{theme}"));

        let mut harness = app(BackendChoice::Mock, mode, Config::default());
        harness.get_by_label("Core #2").click_secondary();
        harness.run_steps(3);
        harness.get_by_label("Rename…").click();
        harness.run_steps(4);
        write(&mut harness, &format!("app_rename_dialog_{theme}"));
    }
}

/// Three graphs in the panel: a temperature on its fixed range, a power reading under
/// Auto Fit, and the total load; all showing the last minute.
fn with_graphs() -> Config {
    let mut config = Config::default();
    for (raw, autofit) in [
        ("cpu:mock/temp.package", false),
        ("cpu:mock/power.package", true),
        ("cpu:mock/usage.total", false),
    ] {
        let mut entry = GraphEntry::new(ChannelId::from_raw(raw));
        entry.autofit = autofit;
        entry.span_s = 60;
        config.graphs.open.push(entry);
    }
    config.graphs.panel_width = Some(560.0);
    config
}

#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_graphs() {
    for (mode, name) in [
        (ThemeMode::Dark, "app_graphs_dark"),
        (ThemeMode::Light, "app_graphs_light"),
    ] {
        let mut harness = app_sized(
            BackendChoice::Mock,
            mode,
            with_graphs(),
            egui::vec2(1240.0, 720.0),
            Duration::from_secs(4),
        );
        assert!(
            harness
                .query_by_label("Close the graph of CPU Package")
                .is_some()
        );
        write(&mut harness, name);
    }
}

/// The pictures in `docs/screenshots/` that the README and the AppStream metadata show:
/// the window with a minute of readings in three graphs, in both themes, and a sensor's
/// context menu. Writes there directly and takes a little over a minute:
///
/// ```bash
/// cargo test -p kwinfo-app --test preview -- --ignored screenshots
/// ```
#[test]
#[ignore = "renders with wgpu and waits a minute; run with --ignored on a machine with a GPU"]
fn screenshots() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screenshots");
    std::fs::create_dir_all(&docs).unwrap();
    let size = egui::vec2(1280.0, 720.0);
    let publish = |harness: &mut Harness<'_, KwinfoApp>, name: &str| {
        write(harness, name);
        let written = ["png", "new.png"]
            .iter()
            .map(|suffix| out_dir().join(format!("{name}.{suffix}")))
            .find(|path| path.exists())
            .unwrap();
        std::fs::copy(written, docs.join(format!("{name}.png"))).unwrap();
    };

    let mut config = with_graphs();
    config.graphs.panel_width = Some(520.0);
    // All three windows sample at the same time, so the two minutes are spent once.
    let mut windows: Vec<_> = [
        (ThemeMode::Dark, "sensor-status-dark"),
        (ThemeMode::Light, "sensor-status-light"),
    ]
    .into_iter()
    .map(|(mode, name)| {
        let harness = app_sized(
            BackendChoice::Mock,
            mode,
            config.clone(),
            size,
            Duration::ZERO,
        );
        (name, harness)
    })
    .collect();
    // The Video view with two minutes in its engine tiles and trends. The trends grow
    // only while the view is drawn, so it is drawn every second.
    let mut video = app_sized(
        BackendChoice::Mock,
        ThemeMode::Dark,
        Config::default(),
        egui::vec2(820.0, 520.0),
        Duration::ZERO,
    );
    video.state_mut().set_view(MainView::Video);
    for _ in 0..122 {
        std::thread::sleep(Duration::from_secs(1));
        video.run_steps(2);
    }
    for (name, harness) in &mut windows {
        harness.run_steps(6);
        publish(harness, name);
    }
    video.run_steps(6);
    publish(&mut video, "video-dark");

    // Narrower, so that the Average column does not stretch across the empty space.
    let mut harness = app_sized(
        BackendChoice::Mock,
        ThemeMode::Dark,
        Config::default(),
        egui::vec2(820.0, 720.0),
        Duration::from_secs(3),
    );
    harness.get_by_label("Core #2").click_secondary();
    harness.run_steps(4);
    publish(&mut harness, "context-menu-dark");

    // The Services view, one service added to the sensors (its row has the mark).
    let mut config = Config::default();
    config.services.set_pinned("system:jellyfin.service", true);
    let mut harness = app_sized(
        BackendChoice::Mock,
        ThemeMode::Dark,
        config,
        egui::vec2(820.0, 480.0),
        Duration::from_secs(1),
    );
    show_services(&mut harness);
    publish(&mut harness, "services-dark");
}

/// The Helper tab: not installed (with Install and Run offered), and running with a note
/// on a source it could not open.
#[test]
#[ignore = "renders with wgpu; run with --ignored on a machine with a GPU"]
fn app_window_helper_tab() {
    use kwinfo_ipc::Capabilities;
    use kwinfo_ipc::client::{self, HelperState, Via};
    let running = HelperState::Running {
        via: Via::Service,
        version: "0.1.0".into(),
        capabilities: Capabilities {
            rapl: true,
            msr: false,
            smart: true,
            gpu_pmu: true,
            gpu_clients: true,
            video_libraries: true,
            notes: vec![
                "The msr kernel module is not loaded, so core VIDs, power limits and package \
                 C-states are missing: sudo modprobe msr (kwinfo-helper install loads it at \
                 every boot)."
                    .into(),
            ],
        },
    };
    for (mode, name, state) in [
        (
            ThemeMode::Dark,
            "app_helper_not_installed_dark",
            HelperState::NotInstalled,
        ),
        (
            ThemeMode::Light,
            "app_helper_not_installed_light",
            HelperState::NotInstalled,
        ),
        (ThemeMode::Dark, "app_helper_running_dark", running.clone()),
        (ThemeMode::Light, "app_helper_running_light", running),
    ] {
        let helper = Some((
            client::fixed(state),
            Some(PathBuf::from("/usr/local/bin/kwinfo-helper")),
        ));
        let mut harness = Harness::builder()
            .with_size(egui::vec2(780.0, 720.0))
            .with_pixels_per_point(1.0)
            .wgpu()
            .build_eframe(move |cc| {
                KwinfoApp::new(
                    cc,
                    Startup {
                        interval_ms: Some(100),
                        theme: Some(mode),
                        helper,
                        ..Startup::in_memory(BackendChoice::Mock)
                    },
                )
            });
        std::thread::sleep(Duration::from_millis(300));
        harness.state_mut().set_settings_tab(SettingsTab::Helper);
        harness.state_mut().set_settings_open(true);
        harness.run_steps(6);
        write(&mut harness, name);
    }
}

/// Tray icons as raw ARGB files in `target/preview/` (`tray-<text>-<size>.argb`), for a
/// look at them with an image tool.
#[test]
#[ignore = "writes preview files; run with --ignored"]
fn tray_icons() {
    use kwinfo_app::theme::DARK;
    use kwinfo_app::tray::render_icon;
    use kwinfo_core::Kind;
    let out = out_dir();
    std::fs::create_dir_all(&out).unwrap();
    for (text, kind) in [
        ("48", Kind::Temperature),
        ("4.3", Kind::Clock),
        ("1.20", Kind::Voltage),
        ("17", Kind::Usage),
        ("1100", Kind::Fan),
    ] {
        for size in [24u32, 48] {
            let data = render_icon(text, DARK.graph_color(kind), size);
            std::fs::write(out.join(format!("tray-{text}-{size}.argb")), data).unwrap();
        }
    }
}
