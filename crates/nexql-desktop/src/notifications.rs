//! The list behind the Notifications tab. It is kept in memory only: a
//! payload can hold private data, so it is never written to disk or a log.

use std::collections::VecDeque;

/// The most entries kept; the oldest make room for new ones.
pub const CAP: usize = 1000;

/// PostgreSQL's longest identifier, in bytes.
const MAX_CHANNEL_BYTES: usize = 63;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Message {
        time: String,
        channel: String,
        payload: String,
        pid: i32,
    },
    /// Where notifications may be missing, and why.
    Gap { time: String, why: String },
}

impl Entry {
    /// A gap matches every filter: it qualifies what is shown around it.
    fn matches(&self, needle: &str) -> bool {
        match self {
            Self::Message {
                channel, payload, ..
            } => {
                needle.is_empty()
                    || channel.to_lowercase().contains(needle)
                    || payload.to_lowercase().contains(needle)
            }
            Self::Gap { .. } => true,
        }
    }
}

#[derive(Debug, Default)]
pub struct Log {
    entries: VecDeque<Entry>,
    /// How many of the oldest were dropped since the list was last cleared.
    pub dropped: usize,
}

impl Log {
    pub fn push(&mut self, entry: Entry) {
        self.entries.push_back(entry);
        if self.entries.len() > CAP {
            self.entries.pop_front();
            self.dropped += 1;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The entry `index`, counted from the oldest.
    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    /// The indexes of what `filter` keeps, newest first.
    pub fn shown(&self, filter: &str) -> Vec<usize> {
        let needle = filter.to_lowercase();
        (0..self.entries.len())
            .rev()
            .filter(|&i| self.entries[i].matches(&needle))
            .collect()
    }
}

/// Why `name` cannot be a channel, if it cannot.
pub fn channel_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Type a channel name.")
    } else if name.len() > MAX_CHANNEL_BYTES {
        Some("A channel name can be at most 63 bytes.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(n: usize) -> Entry {
        Entry::Message {
            time: "12:00:00".into(),
            channel: "Orders".into(),
            payload: format!("row {n}"),
            pid: 1,
        }
    }

    #[test]
    fn the_oldest_are_dropped_and_counted() {
        let mut log = Log::default();
        for n in 0..CAP + 5 {
            log.push(message(n));
        }
        assert_eq!((log.len(), log.dropped), (CAP, 5));
        assert_eq!(log.get(0), Some(&message(5)));
        assert_eq!(log.shown("")[0], CAP - 1, "newest first");
        log.clear();
        assert_eq!((log.len(), log.dropped), (0, 0));
    }

    #[test]
    fn the_filter_reads_channel_and_payload_and_keeps_gaps() {
        let mut log = Log::default();
        log.push(message(1));
        log.push(Entry::Gap {
            time: "12:00:01".into(),
            why: "lost".into(),
        });
        log.push(message(2));
        assert_eq!(log.shown("ROW 2"), [2, 1]);
        assert_eq!(log.shown("orders"), [2, 1, 0]);
        assert_eq!(log.shown("nothing"), [1]);
    }

    #[test]
    fn channel_names_are_checked_in_bytes() {
        assert!(channel_problem("").is_some());
        assert!(channel_problem(&"a".repeat(63)).is_none());
        assert!(channel_problem(&"é".repeat(32)).is_some());
    }
}
