//! A record of which game scripts run in story mode, to learn which are a
//! mission's: the game has no mission flag we know of. Every two seconds the
//! running script threads are listed by the title's own iterator (as
//! `roam::end_scripts` and the host's `threads` do) and each script that
//! started or ended since is written to `sixm-scripts.log`, with the marks
//! the player leaves (`mark`) at a mission's start and end. It only reads.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Mod, natives as n};

const LOOK_EVERY: Duration = Duration::from_secs(2);
const MAX_LOG: u64 = 4 << 20;

struct State {
    looked: Option<Instant>,
    running: Option<BTreeSet<u32>>,
}

static STATE: Mutex<State> = Mutex::new(State { looked: None, running: None });

pub fn tick(m: &Mod) {
    if !crate::story::active(m) {
        STATE.lock().unwrap_or_else(PoisonError::into_inner).running = None;
        return;
    }
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if s.looked.is_some_and(|t| t.elapsed() < LOOK_EVERY) {
        return;
    }
    s.looked = Some(Instant::now());
    let Some(now) = running(m) else { return };
    let (started, ended) = match &s.running {
        None => (now.iter().copied().collect(), Vec::new()),
        Some(was) => changes(was, &now),
    };
    if s.running.is_none() {
        record(&format!("story mode: {} scripts running", now.len()));
    }
    for h in started {
        record(&format!("start {h:08x}"));
    }
    for h in ended {
        record(&format!("end {h:08x}"));
    }
    s.running = Some(now);
}

/// The player's own mark, such as at a mission's start and end.
pub fn mark(words: &str) -> String {
    let text = if words.trim().is_empty() { "-" } else { words.trim() };
    record(&format!("mark {text}"));
    format!("marked in sixm-scripts.log: {text}")
}

/// The name hashes of the running script threads, or `None` if the
/// iterator didn't answer.
fn running(m: &Mod) -> Option<BTreeSet<u32>> {
    m.call(n::SCRIPT_THREAD_ITERATOR_RESET, &Args::new())?;
    let mut all = BTreeSet::new();
    for _ in 0..1024 {
        let id = m.call(n::SCRIPT_THREAD_ITERATOR_GET_NEXT_THREAD_ID, &Args::new())?.uint();
        if id == 0 {
            break;
        }
        let hash = m.call(n::_GET_HASH_OF_THREAD, &Args::new().uint(id)).map_or(0, |r| r.uint());
        if hash != 0 {
            all.insert(hash);
        }
    }
    Some(all)
}

fn changes(was: &BTreeSet<u32>, now: &BTreeSet<u32>) -> (Vec<u32>, Vec<u32>) {
    (now.difference(was).copied().collect(), was.difference(now).copied().collect())
}

fn record(line: &str) {
    keep("sixm-scripts", line);
}

/// Appends a dated line to `<name>.log` in the logs folder; past 4 MB the
/// file becomes `<name>-prev.log`. A failure to write is not reported.
pub(crate) fn keep(name: &str, line: &str) {
    let Some(dir) = crate::crash::logs() else { return };
    let Ok(at) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else { return };
    let row = format!("utc={} {line}\n", at.as_secs());
    let _ = append(&dir, name, &row);
}

fn append(dir: &std::path::Path, name: &str, row: &str) -> std::io::Result<()> {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{name}.log"));
    if let Ok(meta) = fs::metadata(&path)
        && meta.len().saturating_add(row.len() as u64) > MAX_LOG
    {
        fs::rename(&path, dir.join(format!("{name}-prev.log")))?;
    }
    OpenOptions::new().create(true).append(true).open(path)?.write_all(row.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn started_and_ended_scripts() {
        let was: BTreeSet<u32> = [1, 2, 3].into();
        let now: BTreeSet<u32> = [2, 3, 4].into();
        assert_eq!(changes(&was, &now), (vec![4], vec![1]));
        assert_eq!(changes(&now, &now), (vec![], vec![]));
    }
}
