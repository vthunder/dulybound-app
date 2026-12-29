//! Looking deals up at the index, one by one: only so many at once for the
//! whole server, only so many for one page or call, and one the index did not
//! know is not asked for again at once. A deal is not on the public record
//! before it is approved, so an agent may honestly speak of one that is not
//! there; it may also have made it up.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::indexer::{IndexError, Record};
use crate::routes::AppState;

/// One page or call looks up at most this many: those not asked for longest.
/// The others wait for the next.
pub const MOST_A_PASS: usize = 200;
/// How long a lookup waits for its turn.
const TURN: Duration = Duration::from_secs(10);
/// How many deals are remembered before those that no longer matter go.
const REMEMBERED: usize = 20_000;

/// Which of the deals to look up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// Not one that was just not found; [`MOST_A_PASS`] at most.
    Due,
    /// Also one that was just not found: something is about to be decided by
    /// it. [`MOST_A_PASS`] at most.
    Now,
    /// Not one that was just not found; however many there are.
    All,
}

pub struct Lookups {
    turns: Semaphore,
    /// When each deal was last asked for, and whether the index had it.
    asked: Mutex<HashMap<String, (i64, bool)>>,
}

impl Lookups {
    pub fn new(at_once: u64) -> Self {
        Self { turns: Semaphore::new(at_once.clamp(1, 1000) as usize), asked: Mutex::default() }
    }

    fn pick(&self, ids: BTreeSet<String>, which: Which, now: i64, again_after: i64) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        let mut due: Vec<(i64, String)> = ids
            .into_iter()
            .filter_map(|id| match asked.get(&id) {
                Some((at, false)) if which != Which::Now && now - at < again_after => None,
                Some((at, _)) => Some((*at, id)),
                None => Some((0, id)),
            })
            .collect();
        due.sort();
        if which != Which::All {
            due.truncate(MOST_A_PASS);
        }
        due.into_iter().map(|(_, id)| id).collect()
    }

    fn told(&self, id: &str, found: bool, now: i64, again_after: i64) {
        let mut asked = self.asked.lock().unwrap();
        if asked.len() >= REMEMBERED {
            asked.retain(|_, (at, _)| now - *at < again_after);
        }
        asked.insert(id.to_string(), (now, found));
    }
}

/// What the index says of these deals, test deals or real. One that is not in
/// the answer was not asked for just now: nothing is known of it. Once the
/// index fails to answer, the rest are not asked for.
pub async fn deals(st: &AppState, ids: impl IntoIterator<Item = &str>, which: Which) -> HashMap<String, Result<Value, IndexError>> {
    let (now, again_after) = (st.now(), i64::try_from(st.config.caps.ask_again_secs).unwrap_or(i64::MAX));
    let ids = st.lookups.pick(ids.into_iter().map(str::to_string).collect(), which, now, again_after);
    let down = AtomicBool::new(false);
    let down = &down;
    let at_once = st.config.caps.lookups_at_once.clamp(1, 1000) as usize;
    let mut answers = futures_util::stream::iter(ids)
        .map(|id| async move {
            if down.load(Ordering::Relaxed) {
                return (id, None);
            }
            let Ok(Ok(_turn)) = tokio::time::timeout(TURN, st.lookups.turns.acquire()).await else {
                down.store(true, Ordering::Relaxed);
                return (id, Some(Err(IndexError::Unavailable("too many lookups wait".into()))));
            };
            let answer = Record::real(&*st.indexer).agreement(&id).await;
            match &answer {
                Ok(_) => st.lookups.told(&id, true, now, again_after),
                Err(IndexError::NotFound) => st.lookups.told(&id, false, now, again_after),
                Err(_) => down.store(true, Ordering::Relaxed),
            }
            (id, Some(answer))
        })
        .buffer_unordered(at_once);
    let mut all = HashMap::new();
    while let Some((id, answer)) = answers.next().await {
        if let Some(answer) = answer {
            all.insert(id, answer);
        }
    }
    all
}

/// Up to when the index has read the record. "Not found" says nothing of what
/// was written after that. `None`: it could not be told.
pub async fn read_to(st: &AppState) -> Option<i64> {
    match Record::real(&*st.indexer).read_to().await {
        Ok(at) => at,
        Err(e) => {
            tracing::warn!("how far the index has read could not be told: {e:?}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ones_not_asked_for_longest_come_first() {
        let l = Lookups::new(8);
        let ids = || (0..250).map(|n| format!("{n:03}")).collect::<BTreeSet<_>>();
        let first = l.pick(ids(), Which::Due, 1000, 300);
        assert_eq!(first.len(), MOST_A_PASS);
        for id in &first {
            l.told(id, true, 1000, 300);
        }
        let second = l.pick(ids(), Which::Due, 1001, 300);
        assert_eq!(second[..50], ids().into_iter().skip(200).collect::<Vec<_>>());
        assert_eq!(l.pick(ids(), Which::All, 1001, 300).len(), 250);
    }

    #[test]
    fn one_that_was_just_not_found_waits() {
        let l = Lookups::new(8);
        let ids = || BTreeSet::from(["a".to_string()]);
        l.told("a", false, 1000, 300);
        assert!(l.pick(ids(), Which::Due, 1299, 300).is_empty() && l.pick(ids(), Which::All, 1299, 300).is_empty());
        assert_eq!((l.pick(ids(), Which::Due, 1300, 300).len(), l.pick(ids(), Which::Now, 1001, 300).len()), (1, 1));
    }
}
