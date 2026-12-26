//! Indie games (XNA): what they need in Xenia Edge, set up from one prompt,
//! and installing game packages. The parts are in `emulator::indie`.

use super::*;
use crate::emulator::indie as setup;
use crate::library::indie::{installed_dir, LAUNCHER_TITLE};
use crate::library::scanner::GameFormat;

/// The setup while it runs.
#[derive(Debug, Clone)]
pub(super) struct Progress {
    /// "Step 1 of 3 · Xbox 360 system files".
    step: String,
    fraction: f64,
    /// The game to start once everything is in place.
    then: Option<i64>,
}

/// What is missing. Edge counts as missing when it is too old.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Missing {
    edge: bool,
    system_files: bool,
    launcher_update: bool,
}

impl Missing {
    fn any(self) -> bool {
        self.edge || self.system_files || self.launcher_update
    }

    /// The prompt's text: what gets downloaded and from where.
    fn describe(self) -> String {
        let mut parts = Vec::new();
        if self.edge {
            parts.push("Xenia Edge");
        }
        if self.system_files {
            parts.push("Microsoft's Xbox 360 system files (111 MB)");
        }
        if self.launcher_update {
            parts.push("the XNA update (27 MB)");
        }
        let list = match parts.as_slice() {
            [] => String::new(),
            [one] => one.to_string(),
            [first @ .., last] => format!("{} and {last}", first.join(", ")),
        };
        format!("Indie games run in Xenia Edge. Playing them needs {list}.")
    }
}

pub(super) fn is_indie(row: &GameRow) -> bool {
    row.format == GameFormat::Indie.as_str()
}

fn missing(settings: &AppSettings) -> Missing {
    let edge = !settings.build_path(Build::Edge).is_some_and(emulator::detect::is_launchable)
        || !setup::edge_supports(settings.install(Build::Edge).version.as_deref());
    let status = emulator::profile::storage_paths(Build::Edge, settings.storage_override(Build::Edge).as_deref())
        .map(|paths| setup::status(&paths.storage, &paths.content));
    Missing {
        edge,
        system_files: !status.as_ref().is_ok_and(|s| s.system_files),
        launcher_update: !status.is_ok_and(|s| s.launcher_update),
    }
}

/// Is everything indie games need in place?
pub(super) fn ready(settings: &AppSettings) -> bool {
    !missing(settings).any()
}

/// The support row's value while the setup runs.
pub(super) fn busy_text(st: &UiState) -> Option<String> {
    st.indie_setup.as_ref().map(|p| format!("Installing {}%", (p.fraction * 100.0) as u32))
}

/// Check whether indie games can run, for their pages, and fill in the two
/// rows in Settings › Library.
pub(super) fn refresh(ui: &AppWindow, state: &Shared) {
    let mut st = state.lock().unwrap();
    st.indie_ready = ready(&st.settings);
    let support = busy_text(&st).unwrap_or_else(|| if st.indie_ready { "Ready" } else { "Install" }.to_string());
    let count = st.rows.iter().filter(|row| is_indie(row)).count();
    drop(st);
    ui.set_indie_support(support.into());
    ui.set_indie_games(match count {
        0 => "Browse".into(),
        n => format!("{n} in library · Browse").into(),
    });
}

/// Settings › Indie game support, or the same row on an indie game's page.
pub(super) fn support_activated(ui: &AppWindow, state: &Shared) {
    let ready = {
        let st = state.lock().unwrap();
        st.indie_setup.is_none() && ready(&st.settings)
    };
    if ready {
        ui.set_status_message("Indie games are ready. They run in Xenia Edge".into());
    } else {
        offer(ui, state, None);
    }
}

/// Ask to set up indie games, or show the setup already running. `then` is
/// the game to start afterwards.
pub(super) fn offer(ui: &AppWindow, state: &Shared, then: Option<i64>) {
    let missing = {
        let mut st = state.lock().unwrap();
        if let Some(progress) = st.indie_setup.as_mut() {
            progress.then = then.or(progress.then);
            drop(st);
            show_progress(ui, state, true);
            return;
        }
        missing(&st.settings)
    };
    ask_confirm(ui, state, "Set up indie games?".into(), missing.describe(), Confirm::SetUpIndie { then });
    ui.set_exit_yes_label("Install".into());
    ui.set_exit_no_label("Not now".into());
}

fn showing_progress(ui: &AppWindow, st: &UiState) -> bool {
    ui.get_exit_open() && matches!(st.pending_confirm, Some(Confirm::IndieProgress))
}

/// Update the progress prompt and the Settings row; `open` also opens it.
fn show_progress(ui: &AppWindow, state: &Shared, open: bool) {
    let Some(progress) = state.lock().unwrap().indie_setup.clone() else { return };
    let detail = format!("{} · {}%", progress.step, (progress.fraction * 100.0) as u32);
    if open {
        ask_confirm(ui, state, "Setting up indie games".into(), detail, Confirm::IndieProgress);
        ui.set_exit_yes_label("Hide".into());
        ui.set_exit_bar(progress.fraction as f32);
    } else if showing_progress(ui, &state.lock().unwrap()) {
        ui.set_exit_detail(detail.into());
        ui.set_exit_bar(progress.fraction as f32);
    }
    refresh(ui, state);
    // The support row on the open game page counts along.
    let open_game = {
        let st = state.lock().unwrap();
        st.view.get(ui.get_selected_index() as usize).map(|&i| &st.rows[i]).filter(|row| is_indie(row)).map(|row| row.id)
    };
    if let Some(id) = open_game.filter(|_| ui.get_details_open()) {
        refresh_game_content(ui, state, id);
    }
}

/// "Install": get whatever is missing, one step after another.
pub(super) fn start(ui: &AppWindow, state: &Shared, then: Option<i64>) {
    let (needs, storage, portable_root, local_update, rt) = {
        let mut st = state.lock().unwrap();
        if st.indie_setup.is_some() {
            return;
        }
        let needs = missing(&st.settings);
        if needs.edge && st.xenia_downloading {
            drop(st);
            ui.set_status_message("Wait for the Xenia download to finish, then try again".into());
            return;
        }
        let root = st.settings.storage_override(Build::Edge);
        let storage = match emulator::profile::storage_paths(Build::Edge, root.as_deref()) {
            Ok(paths) => paths,
            Err(e) => {
                drop(st);
                ui.set_status_message(format!("Could not locate Xenia Edge's folder: {e}").into());
                return;
            }
        };
        // The launcher's update may already sit in a library folder.
        let local = st
            .found_content
            .iter()
            .find(|f| f.info.title_id == LAUNCHER_TITLE && f.info.is_title_update() && f.info.read_only)
            .map(|f| f.path.clone());
        st.indie_setup = Some(Progress { step: "Starting".into(), fraction: 0.0, then });
        st.xenia_downloading |= needs.edge;
        (needs, storage, root, local, st.rt.clone())
    };
    show_progress(ui, state, true);

    let weak = ui.as_weak();
    let state = Arc::clone(state);
    rt.spawn_blocking(move || {
        let total = [needs.edge, needs.system_files, needs.launcher_update].iter().filter(|&&n| n).count();
        let mut number = 0;
        // Reports a step's progress to the UI, one whole percent at a time.
        let mut step = |name: &str| {
            number += 1;
            let label = format!("Step {number} of {total} · {name}");
            let (weak, state) = (weak.clone(), Arc::clone(&state));
            let mut shown = -1;
            move |fraction: f64| {
                let percent = (fraction * 100.0) as i32;
                if percent == shown {
                    return;
                }
                shown = percent;
                let (label, state) = (label.clone(), Arc::clone(&state));
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if let Some(progress) = state.lock().unwrap().indie_setup.as_mut() {
                        progress.step = label;
                        progress.fraction = fraction;
                    }
                    show_progress(&ui, &state, false);
                });
            }
        };
        let downloads = app_data_dir().join("downloads");
        let outcome = (|| -> Result<(), String> {
            if needs.edge {
                let mut report = step("Xenia Edge");
                report(0.0);
                let client = emulator::download::download_client()?;
                let release = emulator::download::latest_release(&client, Build::Edge)?;
                let path = emulator::download::install(&client, &release, &app_data_dir().join("xenia"), report)?;
                let state = Arc::clone(&state);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let mut st = state.lock().unwrap();
                    let install = InstalledBuild { version: Some(release.tag), portable_root };
                    st.settings.set_build(Build::Edge, path, install);
                    if let Err(e) = st.settings.save(&st.cache) {
                        eprintln!("xenia360: settings save failed: {e}");
                    }
                    sync_build_settings(&ui, &st.settings);
                });
            }
            if needs.system_files {
                let mut report = step("Xbox 360 system files");
                report(0.0);
                setup::install_system_files(&storage.storage, &downloads, report)?;
            }
            if needs.launcher_update {
                let mut report = step("XNA update");
                report(0.0);
                setup::install_launcher_update(&storage.content, local_update.as_deref(), &downloads, report)?;
            }
            Ok(())
        })();
        let _ = weak.upgrade_in_event_loop(move |ui| finished(&ui, &state, needs, outcome));
    });
}

fn finished(ui: &AppWindow, state: &Shared, needs: Missing, outcome: Result<(), String>) {
    let (watching, then, game) = {
        let mut st = state.lock().unwrap();
        let then = st.indie_setup.take().and_then(|p| p.then);
        if needs.edge {
            st.xenia_downloading = false;
        }
        let watching = showing_progress(ui, &st);
        if watching {
            st.pending_confirm = None;
        }
        // Start the game only if it is still the one selected.
        let game = then.filter(|_| st.running.is_none()).and_then(|id| {
            let selected = ui.get_selected_index();
            let row = *st.view.get(selected as usize)?;
            (st.rows[row].id == id).then_some(selected)
        });
        (watching, then, game)
    };
    if watching {
        ui.set_exit_open(false);
    }
    apply_filter(ui, state);
    match outcome {
        Ok(()) => {
            ui.set_status_message("Indie games are ready".into());
            // Hidden prompt: the player moved on, so only say it is done.
            if let Some(index) = game.filter(|_| watching && then.is_some()) {
                launch_game(ui, state, index);
            }
        }
        Err(e) => {
            eprintln!("xenia360: indie game setup failed: {e}");
            crate::sound::play(Sfx::Error);
            ui.set_status_message(format!("Could not set up indie games: {e}").into());
        }
    }
}

/// Settings › Install indie games: choose package files and copy them to
/// Xenia Edge's content folder.
pub(super) fn pick_games(ui: &AppWindow, state: &Shared) {
    let (root, known, rt) = {
        let st = state.lock().unwrap();
        let known: HashSet<String> =
            st.rows.iter().filter(|row| is_indie(row)).filter_map(|row| row.title_id.clone()).collect();
        (content_root_for(&st.settings, Build::Edge), known, st.rt.clone())
    };
    let root = match root {
        Ok(root) => root,
        Err(e) => {
            ui.set_status_message(format!("Could not locate Xenia Edge's content folder: {e}").into());
            return;
        }
    };
    let weak = ui.as_weak();
    let state = Arc::clone(state);
    rt.spawn_blocking(move || {
        let Some(files) = rfd::FileDialog::new().set_title("Choose indie game packages").pick_files() else { return };
        let _ = weak.upgrade_in_event_loop(|ui| ui.set_status_message("Installing indie games…".into()));
        let results: Vec<Result<String, String>> = files.iter().map(|file| install_file(&root, &known, file)).collect();
        for (file, error) in files.iter().zip(&results).filter_map(|(f, r)| Some((f, r.as_ref().err()?))) {
            eprintln!("xenia360: {}: {error}", file.display());
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let installed = results.iter().any(Result::is_ok);
            ui.set_status_message(install_summary(&results).into());
            if installed {
                scan_dirs_async(&ui, Arc::clone(&state));
                let offer_setup = {
                    let st = state.lock().unwrap();
                    st.running.is_none() && st.indie_setup.is_none() && !ready(&st.settings)
                };
                if offer_setup && !ui.get_exit_open() {
                    offer(&ui, &state, None);
                }
            }
        });
    });
}

/// Install one chosen file: a game, or the launcher's own update, which
/// comes from the same places. Returns its name.
fn install_file(root: &Path, known: &HashSet<String>, file: &Path) -> Result<String, String> {
    if emulator::content::read_package(file).is_some_and(|p| p.title_id == LAUNCHER_TITLE && p.is_title_update()) {
        return emulator::content::install(root, file).map(|_| "XNA update".to_string());
    }
    if let Some(game) = library::indie::read(file)
        && known.contains(&game.title_id)
    {
        return Err(format!("{} is already in your library", game.name));
    }
    setup::install_game(root, file).map(|game| game.name)
}

fn install_summary(results: &[Result<String, String>]) -> String {
    let names: Vec<&String> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    let errors: Vec<&String> = results.iter().filter_map(|r| r.as_ref().err()).collect();
    match (names.as_slice(), errors.as_slice()) {
        ([], []) => "No files chosen".into(),
        ([], [error]) => format!("Not installed: {error}"),
        ([], [first, ..]) => format!("None of the {} files could be installed. First: {first}", errors.len()),
        ([name], []) => format!("{name} installed"),
        (many, []) => format!("{} indie games installed", many.len()),
        (some, failed) => format!("{} installed, {} not. First: {}", some.len(), failed.len(), failed[0]),
    }
}

/// Is this installed content an indie game (rather than DLC)?
pub(super) fn is_installed_game(path: &Path, settings: &AppSettings) -> bool {
    content_root_for(settings, Build::Edge).is_ok_and(|root| path.parent() == Some(installed_dir(&root).as_path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_names_only_what_is_missing() {
        let all = Missing { edge: true, system_files: true, launcher_update: true };
        assert_eq!(
            all.describe(),
            "Indie games run in Xenia Edge. Playing them needs Xenia Edge, Microsoft's Xbox 360 system files (111 MB) and the XNA update (27 MB)."
        );
        let one = Missing { edge: false, system_files: false, launcher_update: true };
        assert_eq!(one.describe(), "Indie games run in Xenia Edge. Playing them needs the XNA update (27 MB).");
        assert!(!Missing { edge: false, system_files: false, launcher_update: false }.any());
    }

    #[test]
    fn installing_files_reports_each_outcome() {
        let ok = |name: &str| Ok(name.to_string());
        let err = |e: &str| Err(e.to_string());
        assert_eq!(install_summary(&[ok("Uncraft Me")]), "Uncraft Me installed");
        assert_eq!(install_summary(&[ok("A"), ok("B")]), "2 indie games installed");
        assert_eq!(install_summary(&[err("This file is not an indie game")]), "Not installed: This file is not an indie game");
        assert_eq!(install_summary(&[ok("A"), err("x")]), "1 installed, 1 not. First: x");

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("GAME");
        std::fs::write(&file, library::indie::tests::sample()).unwrap();
        let game = library::indie::read(&file).unwrap();
        let root = dir.path().join("content");
        assert!(install_file(&root, &HashSet::from([game.title_id]), &file).unwrap_err().contains("already in your library"));
        assert_eq!(install_file(&root, &HashSet::new(), &file).unwrap(), "Test & Run");
    }
}
