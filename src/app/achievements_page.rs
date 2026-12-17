//! Dashboard › Achievements: every game the profile has played, newest
//! first, and the chosen game's achievements beside them. Read-only, from
//! the same profile as the header's gamerscore (the active emulator's).

use super::*;
use emulator::achievements::{self as ach, PlayedTitle};

/// Achievement cards per line (mirrors `cols` of the page's grid).
const COLS: i32 = 2;

#[derive(Default)]
pub(super) struct AchPage {
    titles: Vec<PlayedTitle>,
    profile: Option<PathBuf>,
    /// The chosen game, kept when the section is opened again.
    selected: Option<String>,
    /// Bumped on every read, so a late answer for an earlier one is dropped.
    generation: u64,
}

/// 1250 → "1,250".
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "11 of 58 achievements" (a whole share of them, 0.0-1.0).
fn progress(t: &PlayedTitle) -> (String, f32) {
    let share = if t.achievements > 0 { t.unlocked as f32 / t.achievements as f32 } else { 0.0 };
    (format!("{} of {} achievements", t.unlocked, t.achievements), share.clamp(0.0, 1.0))
}

/// Played games newest first; games without achievements left out (as the
/// console's own list does).
fn sorted(mut titles: Vec<PlayedTitle>) -> Vec<PlayedTitle> {
    titles.retain(|t| t.achievements > 0);
    titles.sort_by(|a, b| b.last_played.cmp(&a.last_played).then_with(|| a.name.cmp(&b.name)));
    titles
}

/// The library row of a played game, if it is in the library.
fn library_row<'a>(st: &'a UiState, title_id: &str) -> Option<&'a GameRow> {
    st.rows.iter().find(|row| row.title_id.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(title_id)))
}

/// Entering the section: read the profile's played games again.
pub(super) fn open(ui: &AppWindow, state: &Shared) {
    ui.set_ag_in_grid(false);
    let (source, rt, generation) = {
        let mut st = state.lock().unwrap();
        st.ach_page.generation += 1;
        (achievement_source(&st, st.settings.active_build), st.rt.clone(), st.ach_page.generation)
    };
    if state.lock().unwrap().ach_page.titles.is_empty() {
        ui.set_ag_state(0);
    }
    let weak = ui.as_weak();
    let state = Arc::clone(state);
    rt.spawn_blocking(move || {
        let profile = source.and_then(|(root, preferred)| ach::find_profile(&root, preferred.as_deref()));
        let titles = profile.as_deref().and_then(ach::read_played).map(sorted).unwrap_or_default();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            {
                let mut st = state.lock().unwrap();
                if st.ach_page.generation != generation {
                    return;
                }
                st.ach_page.titles = titles;
                st.ach_page.profile = profile;
            }
            fill(&ui, &state);
        });
    });
}

/// Show the game list and the profile's totals, then the chosen game.
fn fill(ui: &AppWindow, state: &Shared) {
    let (games, summary, state_code, index) = {
        let st = state.lock().unwrap();
        let page = &st.ach_page;
        let games: Vec<AchGame> = page
            .titles
            .iter()
            .map(|t| {
                let row = library_row(&st, &t.title_id);
                let cover = row
                    .and_then(|r| r.cover_path.as_deref())
                    .filter(|p| Path::new(p).exists())
                    .and_then(metadata::cached_image);
                let icon = if cover.is_none() {
                    library::gameinfo::get(&t.title_id)
                        .and_then(|info| info.icon)
                        .and_then(|p| metadata::cached_image(p.to_str()?))
                } else {
                    None
                };
                let (count, share) = progress(t);
                AchGame {
                    name: row.map(display_title).unwrap_or_else(|| t.name.clone()).into(),
                    has_art: cover.is_some() || icon.is_some(),
                    square: cover.is_none(),
                    art: cover.or(icon).unwrap_or_default(),
                    count: count.into(),
                    score: format!("{} / {} G", thousands(t.gamerscore_earned), thousands(t.gamerscore_total)).into(),
                    played: t.last_played.map(|at| format!("Last played {}", unlock_date(at))).unwrap_or_default().into(),
                    share,
                }
            })
            .collect();
        let sum = |f: fn(&PlayedTitle) -> u32| page.titles.iter().map(f).sum::<u32>();
        let summary = format!(
            "{} of {} achievements · {} {} played",
            thousands(sum(|t| t.unlocked)),
            thousands(sum(|t| t.achievements)),
            page.titles.len(),
            if page.titles.len() == 1 { "game" } else { "games" },
        );
        let state_code = if page.profile.is_none() {
            1
        } else if page.titles.is_empty() {
            2
        } else {
            3
        };
        let index = page
            .selected
            .as_ref()
            .and_then(|tid| page.titles.iter().position(|t| &t.title_id == tid))
            .unwrap_or(0);
        (games, (summary, sum(|t| t.gamerscore_total)), state_code, index as i32)
    };
    ui.set_ag_games(slint::ModelRc::new(slint::VecModel::from(games)));
    ui.set_ag_summary(summary.0.into());
    ui.set_ag_score_total(thousands(summary.1).into());
    ui.set_ag_state(state_code);
    if state_code == 3 {
        select(ui, state, index);
    } else {
        ui.set_ag_background("".into());
    }
}

/// Choose the game at `index` and read its achievements on a worker.
fn select(ui: &AppWindow, state: &Shared, index: i32) {
    let (title, profile, row, rt, generation) = {
        let mut st = state.lock().unwrap();
        let Some(title) = usize::try_from(index).ok().and_then(|i| st.ach_page.titles.get(i)).cloned() else {
            return;
        };
        st.ach_page.selected = Some(title.title_id.clone());
        st.ach_page.generation += 1;
        let row = library_row(&st, &title.title_id).cloned();
        (title, st.ach_page.profile.clone(), row, st.rt.clone(), st.ach_page.generation)
    };
    let (count, share) = progress(&title);
    let mut detail = format!(
        "{count} · {} of {} G",
        thousands(title.gamerscore_earned),
        thousands(title.gamerscore_total)
    );
    if let Some(at) = title.last_played {
        detail.push_str(&format!(" · last played {}", unlock_date(at)));
    }
    ui.set_ag_index(index);
    ui.set_ag_title(row.as_ref().map(display_title).unwrap_or_else(|| title.name.clone()).into());
    ui.set_ag_detail(detail.into());
    ui.set_ag_share(share);
    ui.set_ag_in_library(row.is_some());
    ui.set_ag_background(row.as_ref().and_then(|r| r.background_path.clone()).unwrap_or_default().into());
    ui.set_ag_cards(slint::ModelRc::default());
    ui.set_ag_cards_state(0);

    let weak = ui.as_weak();
    let state = Arc::clone(state);
    rt.spawn_blocking(move || {
        let played = profile.as_deref().and_then(|dir| ach::read_title(dir, &title.title_id));
        // The game's own files fill in icons the profile lacks.
        let game = row.as_ref().and_then(|r| library::gameinfo::spa(&title.title_id, Path::new(&r.path)));
        let cards = played
            .as_ref()
            .filter(|t| !t.achievements.is_empty())
            .map(|t| achievement_cards(t, game.as_ref()))
            .unwrap_or_default();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if state.lock().unwrap().ach_page.generation != generation {
                return;
            }
            ui.set_ag_cards_state(if cards.is_empty() { 2 } else { 3 });
            ui.set_ag_cards(slint::ModelRc::new(slint::VecModel::from(achievement_entries(cards))));
        });
    });
}

/// Controller input while the section is shown.
pub(super) fn handle(ui: &AppWindow, state: &Shared, ev: ControllerEvent) {
    use ControllerEvent as E;
    match ev {
        E::LeftShoulder => switch_section(ui, state, -1),
        E::RightShoulder => switch_section(ui, state, 1),
        E::X => open_game_page(ui, state),
        _ if ui.get_ag_in_grid() => grid_input(ui, ev),
        E::Up => step(ui, state, -1),
        E::Down => step(ui, state, 1),
        E::A | E::Right => enter_grid(ui, 0),
        E::B => {
            let previous = state.lock().unwrap().last_library_section;
            open_section(ui, state, previous);
        }
        _ => {}
    }
}

fn step(ui: &AppWindow, state: &Shared, delta: i32) {
    if ui.get_ag_state() != 3 {
        return;
    }
    let count = ui.get_ag_games().row_count() as i32;
    let next = (ui.get_ag_index() + delta).clamp(0, (count - 1).max(0));
    if next != ui.get_ag_index() {
        select(ui, state, next);
    }
}

fn enter_grid(ui: &AppWindow, focus: i32) {
    let count = ui.get_ag_cards().row_count() as i32;
    if ui.get_ag_state() == 3 && count > 0 {
        ui.set_ag_focus(focus.clamp(0, count - 1));
        ui.set_ag_in_grid(true);
    }
}

/// The next card focus for a direction (None: leave the cards, back to the
/// game list). Ends clamp; Down from above a short last line lands on its
/// last card.
fn grid_step(count: i32, focus: i32, ev: ControllerEvent) -> Option<i32> {
    use ControllerEvent as E;
    let col = focus % COLS;
    Some(match ev {
        E::Left if col == 0 => return None,
        E::Left => focus - 1,
        E::Right if col + 1 < COLS && focus + 1 < count => focus + 1,
        E::Up if focus >= COLS => focus - COLS,
        E::Down if focus + COLS < count => focus + COLS,
        E::Down if focus / COLS < (count - 1) / COLS => count - 1,
        E::B => return None,
        _ => focus,
    })
}

fn grid_input(ui: &AppWindow, ev: ControllerEvent) {
    let count = ui.get_ag_cards().row_count() as i32;
    match grid_step(count, ui.get_ag_focus(), ev) {
        Some(focus) => ui.set_ag_focus(focus),
        None => ui.set_ag_in_grid(false),
    }
}

/// X: the chosen game's page, in My Games (games in the library only).
fn open_game_page(ui: &AppWindow, state: &Shared) {
    let Some(row_id) = ({
        let st = state.lock().unwrap();
        st.ach_page.selected.as_deref().and_then(|tid| library_row(&st, tid)).map(|row| row.id)
    }) else {
        return;
    };
    if !state.lock().unwrap().query.is_empty() {
        close_search_clear(ui, state);
    }
    open_section(ui, state, 1);
    let position = {
        let st = state.lock().unwrap();
        st.view.iter().position(|&i| st.rows[i].id == row_id)
    };
    if let Some(position) = position {
        ui.set_selected_index(position as i32);
        ui.set_details_open(true);
    }
}

/// Mouse: a game row was clicked.
pub(super) fn game_clicked(ui: &AppWindow, state: &Shared, index: i32) {
    ui.set_ag_in_grid(false);
    if index != ui.get_ag_index() {
        select(ui, state, index);
    }
}

/// Mouse: an achievement card was clicked.
pub(super) fn card_clicked(ui: &AppWindow, index: i32) {
    enter_grid(ui, index);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(id: &str, played: Option<i64>, achievements: u32) -> PlayedTitle {
        PlayedTitle {
            title_id: id.into(),
            name: id.into(),
            achievements,
            unlocked: 0,
            gamerscore_total: 0,
            gamerscore_earned: 0,
            last_played: played,
        }
    }

    #[test]
    fn newest_first_without_achievementless_titles() {
        let list = sorted(vec![title("A", Some(1), 10), title("B", Some(3), 10), title("C", Some(9), 0), title("D", None, 5)]);
        let ids: Vec<_> = list.iter().map(|t| t.title_id.as_str()).collect();
        assert_eq!(ids, ["B", "A", "D"]);
    }

    #[test]
    fn numbers_and_progress() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1250), "1,250");
        assert_eq!(thousands(1_000_000), "1,000,000");
        let mut t = title("A", None, 58);
        t.unlocked = 11;
        let (text, share) = progress(&t);
        assert_eq!(text, "11 of 58 achievements");
        assert!((share - 11.0 / 58.0).abs() < 1e-6);
    }

    #[test]
    fn grid_moves_in_two_columns() {
        use ControllerEvent as E;
        // 5 cards: lines [0 1] [2 3] [4].
        assert_eq!(grid_step(5, 0, E::Left), None);
        assert_eq!(grid_step(5, 1, E::Left), Some(0));
        assert_eq!(grid_step(5, 1, E::Right), Some(1));
        assert_eq!(grid_step(5, 0, E::Up), Some(0));
        assert_eq!(grid_step(5, 3, E::Down), Some(4), "short last line");
        assert_eq!(grid_step(5, 4, E::Right), Some(4));
        assert_eq!(grid_step(5, 4, E::Up), Some(2));
        assert_eq!(grid_step(5, 2, E::B), None);
    }
}
