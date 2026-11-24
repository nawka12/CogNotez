//! CogNotez 5, Rust + GPUI. Same data folder and database as the Electron v5 build, so either can open it (not both at once).
mod ai;
mod ai_edit;
mod companion;
mod data;
mod i18n;
mod locks;
mod note_view;
mod palette;
mod settings;
mod settings_ai;
mod theme;
mod workspace;

#[cfg(test)]
mod tests;

use anyhow::{Context as _, Result, bail};
use cognotez_core::Store;
use gpui_kit::*;
use std::fs::File;
use std::path::{Path, PathBuf};

/// `COGNOTEZ_DATA_DIR` overrides it (tests, screenshots). Electron's userData for the app name `cognotez-v5`.
fn data_dir() -> PathBuf {
    match std::env::var_os("COGNOTEZ_DATA_DIR") {
        Some(d) => d.into(),
        None => dirs::config_dir().expect("no config dir").join("cognotez-v5"),
    }
}

/// One running instance per data folder. The lock dies with the process; Electron v5 is detected by its SingletonLock.
fn claim(dir: &Path) -> Result<File> {
    let lock = File::options().create(true).write(true).truncate(false).open(dir.join("cognotez-rs.lock"))?;
    if lock.try_lock().is_err() {
        bail!("CogNotez is already running with {}", dir.display());
    }
    // Electron links SingletonLock -> "<host>-<pid>"; a stale link from a crash points at a dead pid.
    #[cfg(target_os = "linux")]
    if let Ok(target) = std::fs::read_link(dir.join("SingletonLock")) {
        let pid = target.to_string_lossy().rsplit('-').next().unwrap_or("").to_string();
        if !pid.is_empty() && Path::new("/proc").join(&pid).exists() {
            bail!("CogNotez (Electron) is already running with {}", dir.display());
        }
    }
    Ok(lock)
}

fn open_store(dir: &Path) -> Result<Store> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let backup = dir.join("backups").join(format!("cognotez-{stamp}.db"));
    Store::open(&dir.join("cognotez.db"), Some(&backup)).context("opening the database")
}

fn main() {
    let dir = data_dir();
    let started = std::fs::create_dir_all(&dir).map_err(Into::into).and_then(|()| claim(&dir)).and_then(|lock| {
        // A restore picked in Settings is applied before the database is opened.
        if let Some(e) = cognotez_core::backup::apply_pending_restore(&dir, chrono::Local::now().naive_local()).error {
            eprintln!("cognotez: restoring the backup failed: {e}");
        }
        Ok((lock, open_store(&dir)?))
    });
    let (_lock, store) = match started {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cognotez: {e:#}");
            std::process::exit(1);
        }
    };
    if let Err(e) = cognotez_core::backup::auto_if_due(&store, &dir, chrono::Local::now().naive_local()) {
        eprintln!("cognotez: automatic backup failed: {e:#}");
    }
    let pref = |key: &str| store.setting_get(key).ok().flatten().and_then(|v| v.as_str().map(String::from));
    i18n::set_lang(&pref("ui.language").unwrap_or_else(|| "system".into()));
    let theme_pref = pref("ui.theme").unwrap_or_else(|| "system".into());

    application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        theme::init(cx);
        workspace::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("CogNotez".into()), ..Default::default() }),
            app_id: Some("cognotez".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            theme::apply(&theme_pref, window, cx);
            cx.new(|cx| workspace::Workspace::new(store, dir, window, cx))
        })
        .expect("failed to open window");
        cx.activate(true);
    });
}
