//! The car a player got out of in story mode.
//!
//! Story mode shares no cars: a player's car is a copy the others make
//! while that player drives, and it was taken away the moment they got out,
//! so the car they had just parked vanished for everyone else.
//!
//! The copy now stays where it stood (`puppets`), and the game of the player
//! who left it goes on saying where the car is: once as they get out, again
//! when it has moved (pushed, hit, towed) and every 20 s, and once when it
//! is gone. The others put their copy there while nobody sits in it. It
//! travels as a second kind of `sixm:storycar` line, so the `storycars`
//! server resource passes it on as it is.
//!
//! Only the game the car is real in says where it is: a copy pushed in
//! another game goes back at the next report. Each report is applied once.
//!
//! A copy another player drives is theirs from then on (`puppets`): the
//! reports went on naming the place of the car that still stood in its
//! owner's game, so the copy went back there, or was taken away, as soon as
//! its new driver got out (2026-12-19).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Guid, Mod, Vector3, game};
use larp_net::Client;

use crate::world;

/// Between two looks at the car we left.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// Reports of a moving car are this far apart: with the looks, well inside
/// the resource's 8 in 4 s.
const SEND_APART: Duration = Duration::from_secs(1);
/// A car that has not moved is reported again this often.
const SAY_AGAIN: Duration = Duration::from_secs(20);
/// Moved (m) or turned (degrees) by more than this, it is reported.
const MOVED: f32 = 0.5;
const TURNED: f32 = 5.0;
/// A copy this far (m, on the ground; up or down) from a report is put there.
const OFF: f32 = 1.0;
const OFF_HIGH: f32 = 2.0;

struct Sender {
    /// The car our player last drove, and its model.
    car: Option<(Guid, u64)>,
    looked: Option<Instant>,
    /// Where it was last reported, its heading, and when.
    sent: Option<([f32; 3], f32, Instant)>,
}

static SENDER: Mutex<Sender> = Mutex::new(Sender { car: None, looked: None, sent: None });

/// What a player's game last said of the car they left.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Report {
    At { model: u64, pos: [f32; 3], heading: f32 },
    Gone { model: u64 },
}

/// Traffic copies whose car our player took, to tell the game they came
/// from: (object, model).
static TOOK: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// Our player drives the car of traffic object `object`, another game's.
pub(crate) fn took(object: u32, model: u64) {
    TOOK.lock().unwrap_or_else(PoisonError::into_inner).push((object, model));
}

/// The line that says so: kind 4, the model, the object in x's place.
fn took_line(object: u32, model: u64) -> String {
    format!("4;{model:016x};{object:08x};{:08x};{:08x};{:04x}", 0, 0, 0)
}

/// The object a kind 4 line names.
fn took_object(line: &str) -> Option<u32> {
    let mut fields = line.split(';');
    if fields.next()? != "4" {
        return None;
    }
    let ok = |f: &str, len: usize| f.len() == len && f.bytes().all(|b| b.is_ascii_hexdigit());
    let (model, object) = (fields.next()?, fields.next()?);
    if !ok(model, 16) || !ok(object, 8) || fields.count() != 3 {
        return None;
    }
    u32::from_str_radix(object, 16).ok().filter(|&id| id != 0)
}

/// By player: their last report, and whether it was applied here.
static SEEN: Mutex<Option<HashMap<u32, (Report, bool)>>> = Mutex::new(None);

pub fn reset() {
    let mut s = SENDER.lock().unwrap_or_else(PoisonError::into_inner);
    (s.car, s.looked, s.sent) = (None, None, None);
    *SEEN.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// A player left the server, or drives again: what they said of the car
/// they left no longer stands.
pub fn forget(player: u32) {
    if let Some(seen) = SEEN.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        seen.remove(&player);
    }
}

/// Each network tick, in story mode: remembers the car our player drives,
/// and once they are out of it says where it is.
pub fn tick(m: &Mod, client: &Client) {
    let mut s = SENDER.lock().unwrap_or_else(PoisonError::into_inner);
    if !crate::story_car_looks::on() || !crate::story::active(m) {
        (s.car, s.looked, s.sent) = (None, None, None);
        return;
    }
    for (object, model) in std::mem::take(&mut *TOOK.lock().unwrap_or_else(PoisonError::into_inner)) {
        client.emit(crate::story_car_looks::EVENT, vec![took_line(object, model).into()]);
    }
    let Some(me) = game::player_ped(m) else { return };
    if let Some(car) = world::vehicle_of(m, me).filter(|&car| world::ped_in_seat(m, car, -1) == Some(me)) {
        if let Some(model) = world::model_of(m, car) {
            s.car = Some((car, model));
        }
        s.sent = None;
        return;
    }
    let Some((car, model)) = s.car else { return };
    let now = Instant::now();
    if s.looked.is_some_and(|at| now.saturating_duration_since(at) < LOOK_EVERY) {
        return;
    }
    s.looked = Some(now);
    match world::existence(m, car) {
        Some(true) if world::model_of(m, car) == Some(model) => {
            let (Some(at), Some(heading)) = (game::coords(m, car), world::heading(m, car)) else { return };
            let at = [at.x, at.y, at.z];
            if due(s.sent.map(|(pos, was, when)| (pos, was, now.saturating_duration_since(when))), at, heading) {
                client.emit(crate::story_car_looks::EVENT, vec![encode(Report::At { model, pos: at, heading }).into()]);
                s.sent = Some((at, heading, now));
            }
        }
        // Gone, or its handle is another car's now.
        Some(_) => {
            client.emit(crate::story_car_looks::EVENT, vec![encode(Report::Gone { model }).into()]);
            (s.car, s.sent) = (None, None);
        }
        // Unread: it stays as it was said.
        None => {}
    }
}

/// Whether to report the car at `at` now, given where it was last reported
/// and how long ago.
fn due(sent: Option<([f32; 3], f32, Duration)>, at: [f32; 3], heading: f32) -> bool {
    let Some((was, turned, ago)) = sent else { return true };
    let moved = (0..3).map(|i| (at[i] - was[i]).powi(2)).sum::<f32>().sqrt();
    ago >= SAY_AGAIN || (ago >= SEND_APART && (moved > MOVED || turn(turned, heading) > TURNED))
}

/// Degrees between two headings, the short way round.
fn turn(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// A report as one line of hex fields: 2 for a place or 3 for gone, the
/// model, x, y and z in centimetres, the heading in hundredths of a degree.
fn encode(report: Report) -> String {
    let cm = |v: f32| (v * 100.0).round() as i32 as u32;
    match report {
        Report::At { model, pos, heading } => format!(
            "2;{model:016x};{:08x};{:08x};{:08x};{:04x}",
            cm(pos[0]), cm(pos[1]), cm(pos[2]), (heading.rem_euclid(360.0) * 100.0).round() as u32 % 36000
        ),
        Report::Gone { model } => format!("3;{model:016x};{:08x};{:08x};{:08x};{:04x}", 0, 0, 0, 0),
    }
}

fn decode(line: &str) -> Option<Report> {
    fn hex(field: Option<&str>, len: usize) -> Option<u64> {
        let f = field.filter(|f| f.len() == len && f.bytes().all(|b| b.is_ascii_hexdigit()))?;
        u64::from_str_radix(f, 16).ok()
    }
    let mut fields = line.split(';');
    let kind = fields.next()?;
    let model = hex(fields.next(), 16).filter(|&m| m != 0)?;
    let mut metres = || hex(fields.next(), 8).map(|v| (v as u32 as i32) as f32 / 100.0);
    let pos = [metres()?, metres()?, metres()?];
    let heading = hex(fields.next(), 4).filter(|&h| h < 36000)? as f32 / 100.0;
    if fields.next().is_some() {
        return None;
    }
    match kind {
        "2" if pos.iter().all(|v| v.abs() < 32_000.0) => Some(Report::At { model, pos, heading }),
        "3" => Some(Report::Gone { model }),
        _ => None,
    }
}

/// A `sixm:storycar` line of kind 2 or 3 from player `from`.
pub fn received(from: u32, line: &str) {
    if let Some(object) = took_object(line) {
        return crate::npcs::taken_from_us(from, object);
    }
    let Some(report) = decode(line) else { return };
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    seen.get_or_insert_with(HashMap::new).insert(from, (report, false));
}

/// Story mode, for the copy `car` of `model` that `player` got out of: puts
/// it where their game last said the car is, once a report, and only while
/// nobody sits in it. True when their game said the car is gone.
pub(crate) fn place(m: &Mod, player: u32, car: Guid, model: u64) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((report, applied)) = seen.as_mut().and_then(|s| s.get_mut(&player)) else { return false };
    match *report {
        Report::Gone { model: theirs } => theirs == model,
        Report::At { model: theirs, pos, heading } if theirs == model && !*applied => {
            let Some(here) = game::coords(m, car) else { return false };
            if crate::vehicle_looks::seats_empty(m, car) != Some(true) {
                return false;
            }
            *applied = true;
            if off([here.x, here.y, here.z], pos) {
                world::set_coords(m, car, Vector3::new(pos[0], pos[1], pos[2]));
                world::set_heading(m, car, heading);
                crate::stats::event(format!("ev=story_car_left phase=placed from={player} model={model:016x}"));
            }
            false
        }
        Report::At { .. } => false,
    }
}

/// Whether a copy at `here` is far enough from the report's place to move.
fn off(here: [f32; 3], to: [f32; 3]) -> bool {
    (here[0] - to[0]).hypot(here[1] - to[1]) > OFF || (here[2] - to[2]).abs() > OFF_HIGH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_goes_there_and_back() {
        let at = Report::At { model: 0x3d45_e1e6_9ec0_9232, pos: [-6613.75, 3872.25, 7.25], heading: 359.5 };
        assert_eq!(decode(&encode(at)), Some(at));
        let gone = Report::Gone { model: 7 };
        assert_eq!(decode(&encode(gone)), Some(gone));
        assert!(encode(at).len() >= 39 && encode(gone).len() >= 39, "the resource's shortest line");
        assert!(encode(at).bytes().all(|b| b.is_ascii_hexdigit() || b == b';'));
    }

    #[test]
    fn a_taken_car_names_its_object() {
        let line = took_line(383, 0x3d45_e1e6_9ec0_9232);
        assert_eq!(took_object(&line), Some(383));
        assert!(line.len() >= 39 && line.bytes().all(|b| b.is_ascii_hexdigit() || b == b';'), "passes the resource's check");
        assert!(decode(&line).is_none(), "not a place report");
        assert!(took_object(&line.replacen("4;", "2;", 1)).is_none());
        assert!(took_object(&took_line(0, 9)).is_none(), "no object");
        assert!(took_object(&format!("{line};0")).is_none());
        assert!(took_object("4;zz").is_none());
    }

    #[test]
    fn a_line_that_is_not_a_report_is_dropped() {
        let line = encode(Report::At { model: 9, pos: [1.0, 2.0, 3.0], heading: 90.0 });
        assert!(decode(&line.replacen("2;", "4;", 1)).is_none(), "another kind");
        assert!(decode(&format!("{line};0")).is_none(), "more fields");
        assert!(decode(&line[..line.len() - 1]).is_none(), "a short field");
        assert!(decode(&line.replace("0000000000000009", "0000000000000000")).is_none(), "no model");
        assert!(decode("2;0000000000000009;7fffffff;00000000;00000000;0000").is_none(), "off the map");
        assert!(decode("2;0000000000000009;00000000;00000000;00000000;ffff").is_none(), "no such heading");
        assert!(decode("").is_none());
    }

    #[test]
    fn a_parked_car_is_said_once_then_when_it_moves() {
        let at = [10.0, 20.0, 5.0];
        let secs = Duration::from_secs;
        assert!(due(None, at, 90.0), "as its driver gets out");
        assert!(!due(Some((at, 90.0, secs(5))), at, 90.0), "standing");
        assert!(due(Some((at, 90.0, secs(5))), [12.0, 20.0, 5.0], 90.0), "pushed");
        assert!(due(Some((at, 359.0, secs(5))), at, 8.0), "turned, across north");
        assert!(!due(Some((at, 359.0, secs(5))), at, 1.0));
        assert!(!due(Some((at, 90.0, Duration::from_millis(300))), [12.0, 20.0, 5.0], 90.0), "not too often");
        assert!(due(Some((at, 90.0, SAY_AGAIN)), at, 90.0), "again after a while");
    }

    #[test]
    fn only_a_copy_out_of_place_is_moved() {
        assert!(!off([0.0, 0.0, 0.0], [0.5, 0.5, 1.0]));
        assert!(off([0.0, 0.0, 0.0], [2.0, 0.0, 0.0]));
        assert!(off([0.0, 0.0, 0.0], [0.0, 0.0, 3.0]), "another deck");
    }
}
