//! The server's hour and weather in story mode, while another player is
//! near. Story mode keeps the game's own clock and weather (a story moves
//! them: a mission may want the night), so two players who met in story
//! mode saw different hours. Near another player and outside cutscenes, the
//! game now takes the server's hour and weather, as in free roam, without
//! stopping the game's clock: it is set again every second, so nothing has
//! to be given back. Where something of the game moved its clock itself (a
//! mission, sleeping), the game keeps its own for a while.
//!
//! Only a cutscene holds it back, and for ten seconds after. It used to wait
//! ten seconds after anything that took the gameplay camera, the pause menu
//! and the map among them: a player who met another with the menu open kept
//! their own night for that long beside the other's morning (2026-12-19).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Mod, game};
use larp_net::{View, World};

use crate::world;

static ON: AtomicBool = AtomicBool::new(true);

pub fn set(on: bool) -> String {
    ON.store(on, Ordering::Relaxed);
    format!("story mode takes the server's hour and weather near other players: {on}")
}

/// Metres: start following within this of another player...
const NEAR: f32 = 200.0;
/// ...and stop past this, so walking along the edge doesn't flip it.
const FAR: f32 = 400.0;
const SET_EVERY: Duration = Duration::from_secs(1);
/// Game minutes the clock may go on by itself between two of our sets. The
/// game's clock runs about a game minute a real second (see `stop_clock`).
const DRIFT: i32 = 20;
/// How long the game keeps its own clock after it moved it itself.
const YIELD: Duration = Duration::from_secs(600);

/// After a cutscene the game keeps its own clock this long.
const AFTER_SCENE: Duration = Duration::from_secs(10);
/// What was set and what the game showed is noted this often.
const SAY_EVERY: Duration = Duration::from_secs(30);

struct State {
    following: bool,
    /// When a cutscene was last running.
    scene: Option<Instant>,
    said: Option<Instant>,
    /// When we last set the clock, and to what (hour, minute).
    last_set: Option<(Instant, (u8, u8))>,
    yield_until: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { following: false, scene: None, said: None, last_set: None, yield_until: None });

/// The world whose weather to hold now, if story mode follows the server's:
/// sets the clock itself. `None`: the game keeps its own hour and weather.
pub fn tick(m: &Mod, view: &View) -> Option<World> {
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let w = view.world_now();
    let now = Instant::now();
    if crate::scene::alone() {
        s.scene = Some(now);
    }
    let held = !ON.load(Ordering::Relaxed)
        || after_scene(s.scene.map(|at| now.saturating_duration_since(at)))
        || s.yield_until.is_some_and(|t| now < t);
    let nearest = if held { None } else { nearest(m, view) };
    let follow = w.is_some() && follow_now(s.following, nearest);
    if follow != s.following {
        m.log(&format!("story clock: {} (nearest player {nearest:?} m)", if follow { "following the server's" } else { "the game's own" }));
    }
    s.following = follow;
    let Some(w) = w.filter(|_| follow) else {
        s.last_set = None;
        return None;
    };
    if let Some((at, set)) = s.last_set
        && let Some(read) = world::clock(m)
        && moved(set, read, at.elapsed())
    {
        m.log(&format!("story clock: the game moved its clock ({set:?} set, {read:?} now); its own for {} s", YIELD.as_secs()));
        s.yield_until = Some(now + YIELD);
        s.following = false;
        s.last_set = None;
        return None;
    }
    if s.last_set.is_none_or(|(at, _)| at.elapsed() >= SET_EVERY) {
        // What the game shows before we set it again: off by more than a
        // minute or two, our set did not take.
        if s.said.is_none_or(|at| now.saturating_duration_since(at) >= SAY_EVERY) {
            s.said = Some(now);
            crate::stats::event(format!("ev=story_clock set={:02}:{:02} read={:?} nearest_m={:.0}",
                w.hour, w.minute, world::clock(m), nearest.unwrap_or(-1.0)));
        }
        world::set_clock(m, w.hour, w.minute, w.second);
        s.last_set = Some((now, (w.hour, w.minute)));
    }
    Some(w)
}

/// Metres to the nearest other player whose state we have.
fn nearest(m: &Mod, view: &View) -> Option<f32> {
    let me = game::coords(m, game::player_ped(m)?)?;
    view.states.iter()
        .filter(|&(&id, _)| Some(id) != view.id)
        .map(|(_, (st, _))| {
            let (dx, dy, dz) = (st.pos[0] - me.x, st.pos[1] - me.y, st.pos[2] - me.z);
            (dx * dx + dy * dy + dz * dz).sqrt()
        })
        .fold(None, |best: Option<f32>, d| Some(best.map_or(d, |b| b.min(d))))
}

/// Whether a cutscene runs or ended too recently: `ago` since it last ran.
fn after_scene(ago: Option<Duration>) -> bool {
    ago.is_some_and(|t| t < AFTER_SCENE)
}

fn follow_now(was: bool, nearest: Option<f32>) -> bool {
    nearest.is_some_and(|d| d <= NEAR || (was && d <= FAR))
}

/// Whether the clock read now is further from what we set `since` ago than
/// the game's own running explains: something of the game set it.
fn moved(set: (u8, u8), read: (i32, i32), since: Duration) -> bool {
    if since > Duration::from_secs(5) {
        return false;
    }
    let minutes = |h: i32, m: i32| h * 60 + m;
    let mut d = minutes(read.0, read.1) - minutes(i32::from(set.0), i32::from(set.1));
    d = d.rem_euclid(24 * 60);
    if d > 12 * 60 {
        d -= 24 * 60;
    }
    let ran = i32::try_from(since.as_secs()).unwrap_or(5) + 1;
    d.abs() > DRIFT + ran
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_near_and_lets_go_far() {
        assert!(follow_now(false, Some(150.0)));
        assert!(!follow_now(false, Some(300.0)), "not yet: past NEAR");
        assert!(follow_now(true, Some(300.0)), "keeps it until FAR");
        assert!(!follow_now(true, Some(450.0)));
        assert!(!follow_now(true, None), "no one near");
    }

    #[test]
    fn only_a_cutscene_holds_the_clock_back() {
        assert!(!after_scene(None), "no cutscene yet: a menu or the map holds nothing");
        assert!(after_scene(Some(Duration::ZERO)), "running");
        assert!(after_scene(Some(Duration::from_secs(9))));
        assert!(!after_scene(Some(AFTER_SCENE)));
    }

    #[test]
    fn a_jump_is_the_game_moving_its_clock() {
        let s = Duration::from_secs(1);
        assert!(!moved((12, 0), (12, 1), s), "the clock's own running");
        assert!(!moved((23, 59), (0, 1), s), "across midnight");
        assert!(moved((12, 0), (20, 0), s), "a mission wanting the night");
        assert!(moved((12, 0), (6, 0), s), "back to the morning");
        assert!(!moved((12, 0), (20, 0), Duration::from_secs(30)), "too long ago to judge");
    }
}
