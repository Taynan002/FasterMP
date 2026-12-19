//! The paint and fitted parts of the car a player drives in story mode.
//!
//! In free roam a driven car is a shared object, and its looks travel with
//! the object (`vehicle_looks`). Story mode shares no cars: a player's car
//! reaches the others as a model in their state, each game makes a copy of
//! that model, and the game picked the copy's paint itself, so everyone saw
//! the same car in another colour.
//!
//! Here the driver's game reads its car's looks and sends them as the net
//! event `sixm:storycar`, which the `storycars` server resource passes on to
//! everyone. Each game keeps the last looks of every player and fits them on
//! that player's copy with `vehicle_looks`' own checks, which only write to
//! a stopped, empty copy: a new copy is fitted before its driver is put in
//! (`fit`), and one that came too late is fitted when it next stands empty.
//! A server without the resource passes nothing on, and all is as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Guid, Mod, game};
use larp_net::{Client, MAX_VEHICLE_LOOKS_PARTS, VehicleLooks};

use crate::world;

pub const EVENT: &str = "sixm:storycar";

static ON: AtomicBool = AtomicBool::new(true);

pub fn set(on: bool) -> String {
    ON.store(on, Ordering::Relaxed);
    format!("story mode shares the looks of the car you drive, and keeps the car a player got out of: {on}")
}

pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Between two reads of our car.
const READ_EVERY: Duration = Duration::from_secs(2);
/// Unchanged looks are said again this often, for a game that joined since
/// or missed them.
const SAY_AGAIN: Duration = Duration::from_secs(15);
/// Changes are sent no closer together than this.
const SEND_APART: Duration = Duration::from_secs(1);

struct Sender {
    read: Option<Instant>,
    /// The car and looks last sent, and when.
    sent: Option<(Guid, String, Instant)>,
    /// Someone joined: say the looks again at the next read.
    newcomer: bool,
}

static SENDER: Mutex<Sender> = Mutex::new(Sender { read: None, sent: None, newcomer: false });

/// The last looks each player sent, by player id. The version is ours: it
/// goes up when a player's looks change, whatever game sent them.
static SEEN: Mutex<Option<HashMap<u32, VehicleLooks>>> = Mutex::new(None);

pub fn reset() {
    let mut s = SENDER.lock().unwrap_or_else(PoisonError::into_inner);
    (s.read, s.sent, s.newcomer) = (None, None, false);
    *SEEN.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

pub fn joined() {
    SENDER.lock().unwrap_or_else(PoisonError::into_inner).newcomer = true;
}

pub fn left(player: u32) {
    if let Some(seen) = SEEN.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        seen.remove(&player);
    }
}

/// Each network tick: reads the car our player drives in story mode and
/// sends its looks when they changed, or again after a while.
pub fn tick(m: &Mod, client: &Client) {
    let mut s = SENDER.lock().unwrap_or_else(PoisonError::into_inner);
    if !ON.load(Ordering::Relaxed) || !crate::story::active(m) {
        (s.read, s.sent) = (None, None);
        return;
    }
    let now = Instant::now();
    let Some(me) = game::player_ped(m) else { return };
    let Some(car) = world::vehicle_of(m, me).filter(|&car| world::ped_in_seat(m, car, -1) == Some(me)) else { return };
    // A car just taken is read at once: its looks have to be there before
    // the others' copies get their driver.
    let taken = s.sent.as_ref().is_none_or(|(was, _, _)| *was != car);
    if !taken && s.read.is_some_and(|at| now.saturating_duration_since(at) < READ_EVERY) {
        return;
    }
    if taken && s.read.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(200)) {
        return;
    }
    s.read = Some(now);
    let Some(model) = world::model_of(m, car) else { return };
    // An unread car says nothing: the looks last sent stand.
    let Some(looks) = crate::vehicle_looks::read(m, car, model) else { return };
    let line = encode(&looks);
    let newcomer = std::mem::take(&mut s.newcomer);
    let due = match &s.sent {
        Some((was, old, at)) if *was == car && *old == line => newcomer || now.saturating_duration_since(*at) >= SAY_AGAIN,
        Some((was, _, at)) => *was != car || now.saturating_duration_since(*at) >= SEND_APART,
        None => true,
    };
    if !due {
        s.newcomer = newcomer;
        return;
    }
    client.emit(EVENT, vec![line.clone().into()]);
    s.sent = Some((car, line, now));
}

/// The looks as one line of hex fields: a format number, the model, the kit,
/// the preset, whether the parts are all of them, then each part's slot and
/// item. One string passes through the server's scripts unchanged, which a
/// table of numbers may not.
fn encode(looks: &VehicleLooks) -> String {
    let mut line = format!("1;{:016x};{:08x};{:08x};{};", looks.model, looks.kit, looks.preset, u8::from(looks.parts_complete));
    for (slot, item) in looks.parts.iter().take(MAX_VEHICLE_LOOKS_PARTS) {
        line.push_str(&format!("{slot:08x}{item:08x}"));
    }
    line
}

/// The looks in a line another game sent, or none if it is not one of ours.
fn decode(line: &str) -> Option<VehicleLooks> {
    let mut fields = line.split(';');
    if fields.next()? != "1" {
        return None;
    }
    fn hex(field: Option<&str>, len: usize) -> Option<&str> {
        field.filter(|f| f.len() == len && f.bytes().all(|b| b.is_ascii_hexdigit()))
    }
    let model = u64::from_str_radix(hex(fields.next(), 16)?, 16).ok()?;
    let kit = u32::from_str_radix(hex(fields.next(), 8)?, 16).ok()?;
    let preset = u32::from_str_radix(hex(fields.next(), 8)?, 16).ok()?;
    let parts_complete = match fields.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let rest = fields.next()?;
    if fields.next().is_some() || model == 0 || rest.len() % 16 != 0 || rest.len() / 16 > MAX_VEHICLE_LOOKS_PARTS
        || !rest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let parts = (0..rest.len() / 16)
        .map(|i| {
            let pair = &rest[i * 16..i * 16 + 16];
            Some((u32::from_str_radix(&pair[..8], 16).ok()?, u32::from_str_radix(&pair[8..], 16).ok()?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(VehicleLooks { version: 1, model, kit, preset, parts, parts_complete, ..VehicleLooks::default() }.canonicalized())
}

/// A `sixm:storycar` event from the server: the player it says sent it, and
/// their line. Ours and anything unreadable is dropped.
pub fn received(me: Option<u32>, args: &[serde_json::Value]) {
    let [from, line] = args else { return };
    let Some(from) = from.as_f64().filter(|f| f.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(f)).map(|f| f as u32) else { return };
    if Some(from) == me {
        return;
    }
    let Some(line) = line.as_str() else { return };
    // The car they got out of: where it is, or that it is gone.
    if line.starts_with("2;") || line.starts_with("3;") || line.starts_with("4;") {
        return crate::story_car_left::received(from, line);
    }
    let Some(looks) = decode(line) else { return };
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let seen = seen.get_or_insert_with(HashMap::new);
    let version = next_version(seen.get(&from), &looks);
    if seen.get(&from).is_none_or(|old| old.version != version) {
        crate::stats::event(format!("ev=story_car_looks phase=received from={from} model={:016x} parts={} version={version}", looks.model, looks.parts.len()));
    }
    seen.insert(from, VehicleLooks { version, ..looks });
}

/// The version to keep `new` under: the old one's while nothing changed, one
/// more when it did.
fn next_version(old: Option<&VehicleLooks>, new: &VehicleLooks) -> u32 {
    match old {
        None => 1,
        Some(old) if VehicleLooks { version: old.version, ..new.clone() } == *old => old.version,
        Some(old) => old.version.saturating_add(1),
    }
}

/// Story mode, for `player`'s own copy `car` of `model`: fits the looks they
/// sent, if any. True while a new, still empty copy should wait for its
/// first fitting before the driver is put in (a quarter of a second at
/// most); the fitting itself goes on at each call after that.
pub(crate) fn fit(m: &Mod, player: u32, car: Guid, model: u64, state: &mut crate::vehicle_looks::PatrolLooks) -> bool {
    if !ON.load(Ordering::Relaxed) {
        return false;
    }
    let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(looks) = seen.as_ref().and_then(|s| s.get(&player)).filter(|l| l.model == model) else { return false };
    state.prepare(m, player, player, car, model, Some(looks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looks() -> VehicleLooks {
        VehicleLooks {
            version: 1,
            model: 0x3d45_e1e6_9ec0_9232,
            kit: 0x1234_5678,
            preset: 9,
            parts: vec![(0xFDB5_08CB, 0x7ede_ed60), (0x9685_3611, 0xf4c6_6348)],
            ..VehicleLooks::default()
        }
        .canonicalized()
    }

    #[test]
    fn a_line_carries_the_looks_there_and_back() {
        let sent = looks();
        assert_eq!(decode(&encode(&sent)), Some(sent.clone()));
        let none = VehicleLooks { parts: Vec::new(), parts_complete: false, ..sent };
        assert_eq!(decode(&encode(&none)), Some(none.canonicalized()));
    }

    #[test]
    fn a_line_that_is_not_ours_is_dropped() {
        let line = encode(&looks());
        assert!(decode(&line.replacen("1;", "2;", 1)).is_none(), "another format");
        assert!(decode(&line[..line.len() - 1]).is_none(), "half a part");
        assert!(decode(&format!("{line};")).is_none(), "more fields");
        assert!(decode(&line.replace("3d45e1e69ec09232", "0000000000000000")).is_none(), "no model");
        assert!(decode(&line.replace("12345678", "1234567g")).is_none(), "not hex");
        assert!(decode("").is_none());
        let many = format!("1;{:016x};{:08x};{:08x};1;{}", 7, 1, 1, "00000001".repeat(2 * (MAX_VEHICLE_LOOKS_PARTS + 1)));
        assert!(decode(&many).is_none(), "more parts than the limit");
    }

    #[test]
    fn the_version_goes_up_only_when_the_looks_change() {
        let first = looks();
        assert_eq!(next_version(None, &first), 1);
        let kept = VehicleLooks { version: 4, ..first.clone() };
        assert_eq!(next_version(Some(&kept), &first), 4, "said again");
        let repainted = VehicleLooks { parts: vec![(0xFDB5_08CB, 0x4d51_534e)], ..first };
        assert_eq!(next_version(Some(&kept), &repainted), 5);
    }
}
