//! The play queue as a plain state machine: which item plays, in which order, and what happens
//! at the ends. It knows nothing about sound or the window.
//!
//! * The queue holds the list a track was started from, in list order, and a play order over
//!   it: the list order, or a shuffled order when shuffle is on.
//! * Turning shuffle on keeps the current item and shuffles the others after it; turning it off
//!   goes back to the list order at the current item.
//! * At the end of the order, repeat `Off` stops, `All` starts again from the first item, and
//!   `One` repeats the current item when it ends by itself. Pressing next with `One` moves on
//!   like `All`.
//! * Previous at the first item stays there with `Off`, and goes to the last item otherwise.
//! * A queue can hold items with none of them current (a queue restored at start whose current
//!   item is gone): they all count as upcoming, and moving on starts the first of them.
//! * The upcoming items can be removed, cleared and reordered without touching the current one.
//!   With shuffle off the list order changes with them; with shuffle on only the play order does.

use serde::{Deserialize, Serialize};

/// What happens when the queue reaches its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    /// Stop after the last item.
    #[default]
    Off,
    /// Start again from the first item.
    All,
    /// Play the current item again when it ends.
    One,
}

impl RepeatMode {
    /// The next mode in the order the repeat button cycles through: off, all, one.
    pub fn cycled(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    /// A short description for the repeat button.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Repeat: off",
            Self::All => "Repeat: all",
            Self::One => "Repeat: one",
        }
    }
}

/// Why the queue moves to the next item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advance {
    /// The current item played to its end.
    Ended,
    /// The listener asked for the next item, or the current one could not be played.
    Skip,
}

/// A small pseudo-random generator (xorshift64*), good enough to shuffle a play list and
/// reproducible from a seed in tests.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // Zero is the one state xorshift never leaves.
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    /// A seed from the clock, different on every start.
    pub fn from_time() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |elapsed| elapsed.as_nanos());
        // Only the low bits matter for a seed.
        Self::new(nanos as u64)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number in `0..bound`, or 0 when `bound` is 0.
    pub fn below(&mut self, bound: usize) -> usize {
        let bound = bound as u64;
        if bound == 0 {
            0
        } else {
            // The remainder is below `bound`, which came from a `usize`.
            (self.next_u64() % bound) as usize
        }
    }

    /// Shuffles `items` in place (Fisher–Yates).
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for last in (1..items.len()).rev() {
            let other = self.below(last + 1);
            items.swap(last, other);
        }
    }
}

/// The play queue. See the module documentation for the rules.
#[derive(Debug, Clone)]
pub struct Queue<T> {
    items: Vec<T>,
    /// Play order: indexes into `items`.
    order: Vec<usize>,
    /// Index into `order` of the current item; `None` when the queue is empty.
    position: Option<usize>,
    shuffle: bool,
    repeat: RepeatMode,
    rng: Rng,
    /// Counts the changes of items, order and current item (to know when to save the queue).
    revision: u64,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self::new(Rng::from_time())
    }
}

impl<T> Queue<T> {
    pub fn new(rng: Rng) -> Self {
        Self {
            items: Vec::new(),
            order: Vec::new(),
            position: None,
            shuffle: false,
            repeat: RepeatMode::Off,
            rng,
            revision: 0,
        }
    }

    /// A number that changes whenever the items, their order or the current item change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Replaces the queue with `items` and makes the item at `start` (in list order) current.
    /// A `start` past the end is clamped to the last item.
    pub fn set_items(&mut self, items: Vec<T>, start: usize) {
        self.changed();
        self.items = items;
        if self.items.is_empty() {
            self.order.clear();
            self.position = None;
            return;
        }
        let start = start.min(self.items.len() - 1);
        self.order = (0..self.items.len()).collect();
        if self.shuffle {
            self.shuffle_after(start);
        } else {
            self.position = Some(start);
        }
    }

    /// Empties the queue.
    pub fn clear(&mut self) {
        self.changed();
        self.items.clear();
        self.order.clear();
        self.position = None;
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    /// Turns shuffle on or off, keeping the current item current.
    pub fn set_shuffle(&mut self, shuffle: bool) {
        if shuffle == self.shuffle {
            return;
        }
        self.shuffle = shuffle;
        self.changed();
        let Some(current) = self.current_list_index() else {
            // Nothing current: every item is upcoming, in list order or shuffled.
            self.order = (0..self.items.len()).collect();
            if shuffle {
                self.rng.shuffle(&mut self.order);
            }
            return;
        };
        self.order = (0..self.items.len()).collect();
        if shuffle {
            self.shuffle_after(current);
        } else {
            self.position = Some(current);
        }
    }

    /// Puts the list item `first` first in the order, followed by the others shuffled.
    fn shuffle_after(&mut self, first: usize) {
        let mut rest: Vec<usize> = (0..self.items.len()).filter(|&i| i != first).collect();
        self.rng.shuffle(&mut rest);
        self.order = std::iter::once(first).chain(rest).collect();
        self.position = Some(0);
    }

    /// Replaces the items that `newer` has a newer form of; nothing else about the queue
    /// changes.
    pub fn refresh(&mut self, newer: impl Fn(&T) -> Option<T>) {
        for item in &mut self.items {
            if let Some(newer) = newer(item) {
                *item = newer;
            }
        }
    }

    /// The current item.
    pub fn current(&self) -> Option<&T> {
        self.items.get(self.current_list_index()?)
    }

    /// The list index of the current item.
    pub fn current_list_index(&self) -> Option<usize> {
        self.order.get(self.position?).copied()
    }

    /// The position of the current item in the play order.
    pub fn position(&self) -> Option<usize> {
        self.position
    }

    /// The items after the current one, in play order (without wrapping around). With no
    /// current item, every item.
    pub fn upcoming(&self) -> impl Iterator<Item = &T> {
        let start = self.upcoming_start();
        self.order
            .get(start..)
            .unwrap_or_default()
            .iter()
            .filter_map(|&index| self.items.get(index))
    }

    /// Index into the play order of the first upcoming item.
    fn upcoming_start(&self) -> usize {
        self.position.map_or(0, |position| position + 1)
    }

    /// The number of items after the current one.
    pub fn upcoming_len(&self) -> usize {
        self.order.len().saturating_sub(self.upcoming_start())
    }

    /// Moves to the next item and returns it, or `None` when the queue stops (at the end with
    /// repeat off, or when it is empty). When it stops, the last item stays current. With no
    /// current item, the first item becomes current.
    pub fn advance(&mut self, reason: Advance) -> Option<&T> {
        let Some(position) = self.position else {
            if self.order.is_empty() {
                return None;
            }
            self.changed();
            self.position = Some(0);
            return self.current();
        };
        if reason == Advance::Ended && self.repeat == RepeatMode::One {
            return self.current();
        }
        self.changed();
        if position + 1 < self.order.len() {
            self.position = Some(position + 1);
        } else if self.repeat == RepeatMode::Off {
            return None;
        } else {
            self.position = Some(0);
        }
        self.current()
    }

    /// Moves to the previous item and returns it. At the first item it stays there with repeat
    /// off, and goes to the last item otherwise.
    pub fn previous(&mut self) -> Option<&T> {
        let position = self.position?;
        self.changed();
        if position > 0 {
            self.position = Some(position - 1);
        } else if self.repeat != RepeatMode::Off {
            self.position = Some(self.order.len().saturating_sub(1));
        }
        self.current()
    }

    /// Puts `item` right after the current item, so that it plays next, with shuffle on or off.
    /// In list order it is placed after the current item too, so it still comes next when
    /// shuffle is turned off. An empty queue simply gets `item` as its current item.
    pub fn insert_next(&mut self, item: T) {
        if self.items.is_empty() {
            self.set_items(vec![item], 0);
            return;
        }
        self.changed();
        let (Some(position), Some(current)) = (self.position, self.current_list_index()) else {
            // Nothing current: the item goes first, in the list and in the play order.
            for index in &mut self.order {
                *index += 1;
            }
            self.items.insert(0, item);
            self.order.insert(0, 0);
            return;
        };
        let at = (current + 1).min(self.items.len());
        self.items.insert(at, item);
        for index in &mut self.order {
            if *index >= at {
                *index += 1;
            }
        }
        let slot = (position + 1).min(self.order.len());
        self.order.insert(slot, at);
    }

    /// Adds `item` at the end of the play order (and of the list), with shuffle on or off. An
    /// empty queue simply gets `item` as its current item.
    pub fn push_back(&mut self, item: T) {
        if self.items.is_empty() {
            self.set_items(vec![item], 0);
            return;
        }
        self.changed();
        self.items.push(item);
        self.order.push(self.items.len() - 1);
    }

    /// Makes the item `offset` places after the current one (as listed by [`Self::upcoming`],
    /// counting from 0) current, and returns it.
    pub fn jump_ahead(&mut self, offset: usize) -> Option<&T> {
        let target = self.upcoming_start().checked_add(offset)?;
        if target < self.order.len() {
            self.changed();
            self.position = Some(target);
            self.current()
        } else {
            None
        }
    }
    /// Removes the upcoming item `offset` places after the current one (as listed by
    /// [`Self::upcoming`], counting from 0) and returns it. The current item stays current.
    pub fn remove_upcoming(&mut self, offset: usize) -> Option<T> {
        let slot = self.upcoming_start().checked_add(offset)?;
        if slot >= self.order.len() {
            return None;
        }
        self.changed();
        let index = self.order.remove(slot);
        for other in &mut self.order {
            if *other > index {
                *other -= 1;
            }
        }
        if index < self.items.len() {
            Some(self.items.remove(index))
        } else {
            None
        }
    }

    /// Removes every item after the current one in the play order. The current item and the
    /// items played before it stay. With no current item, the queue is emptied.
    pub fn clear_upcoming(&mut self) {
        let start = self.upcoming_start();
        if start >= self.order.len() {
            return;
        }
        let Some(position) = self.position else {
            self.clear();
            return;
        };
        self.changed();
        let mut keep = vec![false; self.items.len()];
        for &index in self.order.get(..start).unwrap_or_default() {
            if let Some(flag) = keep.get_mut(index) {
                *flag = true;
            }
        }
        // New list indexes of the items kept, in list order.
        let mut new_index = vec![None; self.items.len()];
        let mut next = 0;
        for (index, kept) in keep.iter().enumerate() {
            if *kept && let Some(slot) = new_index.get_mut(index) {
                *slot = Some(next);
                next += 1;
            }
        }
        let items = std::mem::take(&mut self.items);
        self.items = items
            .into_iter()
            .zip(keep.iter())
            .filter_map(|(item, kept)| kept.then_some(item))
            .collect();
        self.order = self
            .order
            .iter()
            .take(start)
            .filter_map(|&index| new_index.get(index).copied().flatten())
            .collect();
        self.position = Some(position.min(self.order.len().saturating_sub(1)));
    }

    /// Moves the upcoming item at `from` to `to` (both counted like [`Self::remove_upcoming`]);
    /// `to` past the end moves it last. The current item stays current. With shuffle off the
    /// list order follows, so that the change survives turning shuffle on and off.
    pub fn move_upcoming(&mut self, from: usize, to: usize) {
        let start = self.upcoming_start();
        let count = self.upcoming_len();
        if from >= count || count == 0 {
            return;
        }
        let to = to.min(count - 1);
        if from == to {
            return;
        }
        self.changed();
        let index = self.order.remove(start + from);
        self.order.insert(start + to, index);
        if !self.shuffle {
            self.follow_play_order();
        }
    }

    /// Reorders the items into the play order, which then becomes the plain list order. Only
    /// used with shuffle off, where both orders are the same.
    fn follow_play_order(&mut self) {
        let mut slots: Vec<Option<T>> = std::mem::take(&mut self.items)
            .into_iter()
            .map(Some)
            .collect();
        self.items = self
            .order
            .iter()
            .filter_map(|&index| slots.get_mut(index).and_then(Option::take))
            .collect();
        self.order = (0..self.items.len()).collect();
    }

    /// The items in list order, the play order and the current position, to be saved.
    pub fn parts(&self) -> (&[T], &[usize], Option<usize>) {
        (&self.items, &self.order, self.position)
    }

    /// Restores a queue saved with [`Self::parts`]. An `order` that is not a permutation of the
    /// items (or not the list order while shuffle is off) is replaced by the list order, and a
    /// `position` past the end means that nothing is current.
    pub fn restore(&mut self, items: Vec<T>, order: Vec<usize>, position: Option<usize>) {
        self.changed();
        let count = items.len();
        let mut seen = vec![false; count];
        let is_permutation = order.len() == count
            && order.iter().all(|&index| match seen.get_mut(index) {
                Some(flag) if !*flag => {
                    *flag = true;
                    true
                }
                _ => false,
            });
        let is_list_order = order.iter().enumerate().all(|(slot, &index)| slot == index);
        let current = position.and_then(|position| order.get(position).copied());
        if is_permutation && (self.shuffle || is_list_order) {
            self.order = order;
            self.position = position.filter(|&position| position < count);
        } else {
            // The list order instead; the same item stays current when it can be found.
            self.order = (0..count).collect();
            self.position = if is_permutation {
                current
            } else {
                position.filter(|&position| position < count)
            };
        }
        self.items = items;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(items: &[&'static str], start: usize) -> Queue<&'static str> {
        let mut queue = Queue::new(Rng::new(7));
        queue.set_items(items.to_vec(), start);
        queue
    }

    fn upcoming(queue: &Queue<&'static str>) -> Vec<&'static str> {
        queue.upcoming().copied().collect()
    }

    #[test]
    fn an_empty_queue_has_nothing_to_play() {
        let mut queue: Queue<&str> = Queue::new(Rng::new(1));
        assert!(queue.is_empty());
        assert_eq!(queue.current(), None);
        assert_eq!(queue.advance(Advance::Skip), None);
        assert_eq!(queue.advance(Advance::Ended), None);
        assert_eq!(queue.previous(), None);
        assert_eq!(queue.jump_ahead(0), None);
        assert_eq!(upcoming(&queue), Vec::<&str>::new());
        queue.set_shuffle(true);
        queue.set_items(Vec::new(), 3);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn items_play_in_list_order_from_the_start_item() {
        let mut queue = queue(&["a", "b", "c", "d"], 1);
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(upcoming(&queue), ["c", "d"]);
        assert_eq!(queue.advance(Advance::Ended), Some(&"c"));
        assert_eq!(queue.advance(Advance::Skip), Some(&"d"));
        assert_eq!(queue.position(), Some(3));
        assert_eq!(upcoming(&queue), Vec::<&str>::new());
    }

    #[test]
    fn a_start_past_the_end_is_clamped() {
        let queue = queue(&["a", "b"], 9);
        assert_eq!(queue.current(), Some(&"b"));
    }

    #[test]
    fn repeat_off_stops_at_the_end_and_keeps_the_last_item() {
        let mut queue = queue(&["a", "b"], 1);
        assert_eq!(queue.advance(Advance::Ended), None);
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(queue.advance(Advance::Skip), None);
        assert_eq!(queue.current(), Some(&"b"));
    }

    #[test]
    fn repeat_all_wraps_around_both_ways() {
        let mut queue = queue(&["a", "b", "c"], 2);
        queue.set_repeat(RepeatMode::All);
        assert_eq!(queue.advance(Advance::Ended), Some(&"a"));
        assert_eq!(queue.previous(), Some(&"c"));
        assert_eq!(queue.advance(Advance::Skip), Some(&"a"));
    }

    #[test]
    fn repeat_one_replays_on_end_but_next_moves_on() {
        let mut queue = queue(&["a", "b"], 0);
        queue.set_repeat(RepeatMode::One);
        assert_eq!(queue.advance(Advance::Ended), Some(&"a"));
        assert_eq!(queue.advance(Advance::Ended), Some(&"a"));
        assert_eq!(queue.advance(Advance::Skip), Some(&"b"));
        assert_eq!(queue.advance(Advance::Skip), Some(&"a"), "wraps like all");
        assert_eq!(queue.previous(), Some(&"b"), "wraps backwards too");
    }

    #[test]
    fn previous_stays_at_the_first_item_with_repeat_off() {
        let mut queue = queue(&["a", "b", "c"], 1);
        assert_eq!(queue.previous(), Some(&"a"));
        assert_eq!(queue.previous(), Some(&"a"));
        assert_eq!(queue.position(), Some(0));
    }

    #[test]
    fn repeat_modes_cycle_off_all_one() {
        assert_eq!(RepeatMode::default(), RepeatMode::Off);
        assert_eq!(RepeatMode::Off.cycled(), RepeatMode::All);
        assert_eq!(RepeatMode::All.cycled(), RepeatMode::One);
        assert_eq!(RepeatMode::One.cycled(), RepeatMode::Off);
        assert_eq!(RepeatMode::One.label(), "Repeat: one");
    }

    #[test]
    fn shuffle_keeps_the_current_item_and_plays_every_item_once() {
        let items: Vec<&str> = vec!["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut queue = queue(&items, 3);
        queue.set_shuffle(true);
        assert!(queue.shuffle());
        assert_eq!(queue.current(), Some(&"d"));
        assert_eq!(queue.position(), Some(0));
        let mut played = vec![*queue.current().unwrap()];
        while let Some(item) = queue.advance(Advance::Ended) {
            played.push(*item);
        }
        assert_eq!(played.len(), items.len());
        let mut sorted = played.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, items, "every item exactly once");
        assert_ne!(
            played,
            ["d", "e", "f", "g", "h", "a", "b", "c"],
            "not the list order"
        );
    }

    #[test]
    fn turning_shuffle_off_returns_to_list_order_at_the_current_item() {
        let mut queue = queue(&["a", "b", "c", "d", "e"], 0);
        queue.set_shuffle(true);
        queue.advance(Advance::Skip);
        let current = *queue.current().unwrap();
        queue.set_shuffle(false);
        assert_eq!(queue.current(), Some(&current));
        let index = ["a", "b", "c", "d", "e"]
            .iter()
            .position(|item| *item == current)
            .unwrap();
        assert_eq!(queue.position(), Some(index));
        assert_eq!(upcoming(&queue).len(), 4 - index);
    }

    #[test]
    fn a_new_list_is_shuffled_from_its_start_item_when_shuffle_is_on() {
        let mut queue: Queue<&str> = Queue::new(Rng::new(3));
        queue.set_shuffle(true);
        queue.set_items(vec!["a", "b", "c", "d"], 2);
        assert_eq!(queue.current(), Some(&"c"));
        assert_eq!(upcoming(&queue).len(), 3);
        assert!(!upcoming(&queue).contains(&"c"));
    }

    #[test]
    fn shuffle_is_reproducible_from_a_seed() {
        let order = |seed| {
            let mut queue: Queue<u32> = Queue::new(Rng::new(seed));
            queue.set_shuffle(true);
            queue.set_items((0..20).collect(), 0);
            queue.upcoming().copied().collect::<Vec<_>>()
        };
        assert_eq!(order(42), order(42));
        assert_ne!(order(42), order(43));
    }

    #[test]
    fn jumping_ahead_selects_an_upcoming_item() {
        let mut queue = queue(&["a", "b", "c", "d"], 0);
        assert_eq!(queue.jump_ahead(1), Some(&"c"));
        assert_eq!(upcoming(&queue), ["d"]);
        assert_eq!(queue.jump_ahead(1), None, "past the end");
        assert_eq!(queue.current(), Some(&"c"));
        assert_eq!(queue.jump_ahead(usize::MAX), None);
    }

    #[test]
    fn an_item_inserted_next_plays_next_in_list_order() {
        let mut queue = queue(&["a", "b", "c", "d"], 1);
        queue.insert_next("x");
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(upcoming(&queue), ["x", "c", "d"]);
        queue.insert_next("y");
        assert_eq!(upcoming(&queue), ["y", "x", "c", "d"], "the newest first");
        assert_eq!(queue.len(), 6);
        assert_eq!(queue.advance(Advance::Skip), Some(&"y"));
        assert_eq!(queue.advance(Advance::Skip), Some(&"x"));
        assert_eq!(queue.advance(Advance::Skip), Some(&"c"));
        assert_eq!(queue.previous(), Some(&"x"));
        // Previous goes back over the earlier items in list order.
        queue.previous();
        queue.previous();
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(queue.previous(), Some(&"a"));
    }

    #[test]
    fn an_item_inserted_next_plays_next_with_shuffle() {
        let items: Vec<&str> = vec!["a", "b", "c", "d", "e", "f"];
        let mut queue = queue(&items, 0);
        queue.set_shuffle(true);
        queue.advance(Advance::Skip);
        let current = *queue.current().unwrap();
        let before = upcoming(&queue);
        queue.insert_next("x");
        assert_eq!(queue.current(), Some(&current));
        let after = upcoming(&queue);
        assert_eq!(after[0], "x");
        assert_eq!(after[1..], before[..], "the rest keeps its shuffled order");
        assert_eq!(queue.advance(Advance::Ended), Some(&"x"));
        // Turning shuffle off keeps x where it is in list order: right after the item that
        // was current when it was added.
        queue.set_shuffle(false);
        assert_eq!(queue.current(), Some(&"x"));
        queue.previous();
        assert_eq!(queue.current(), Some(&current));
    }

    #[test]
    fn an_item_inserted_next_then_shuffle_off_still_comes_next() {
        let mut queue = queue(&["a", "b", "c", "d", "e"], 0);
        queue.set_shuffle(true);
        let current = *queue.current().unwrap();
        queue.insert_next("x");
        queue.set_shuffle(false);
        assert_eq!(queue.current(), Some(&current));
        assert_eq!(upcoming(&queue).first(), Some(&"x"));
    }

    #[test]
    fn an_item_added_to_the_queue_plays_last() {
        let mut queue = queue(&["a", "b", "c"], 0);
        queue.push_back("x");
        assert_eq!(upcoming(&queue), ["b", "c", "x"]);
        assert_eq!(queue.current(), Some(&"a"));

        let mut shuffled = queue_with_shuffle(&["a", "b", "c", "d", "e"], 2);
        let before = upcoming(&shuffled);
        shuffled.push_back("x");
        let after = upcoming(&shuffled);
        assert_eq!(after.last(), Some(&"x"));
        assert_eq!(after[..after.len() - 1], before[..]);
        shuffled.set_shuffle(false);
        assert_eq!(
            upcoming(&shuffled).last(),
            Some(&"x"),
            "last in list order too"
        );
    }

    #[test]
    fn an_empty_queue_starts_with_the_added_item() {
        for next in [true, false] {
            for shuffle in [true, false] {
                let mut queue: Queue<&str> = Queue::new(Rng::new(9));
                queue.set_shuffle(shuffle);
                if next {
                    queue.insert_next("x");
                } else {
                    queue.push_back("x");
                }
                assert_eq!(queue.current(), Some(&"x"));
                assert_eq!(queue.position(), Some(0));
                assert!(upcoming(&queue).is_empty());
            }
        }
    }

    #[test]
    fn items_added_at_the_last_item_are_reached_by_advancing() {
        let mut queue = queue(&["a", "b"], 1);
        queue.push_back("y");
        queue.insert_next("x");
        assert_eq!(upcoming(&queue), ["x", "y"]);
        assert_eq!(queue.advance(Advance::Ended), Some(&"x"));
        assert_eq!(queue.advance(Advance::Ended), Some(&"y"));
        assert_eq!(queue.advance(Advance::Ended), None);
    }

    fn queue_with_shuffle(items: &[&'static str], start: usize) -> Queue<&'static str> {
        let mut queue = Queue::new(Rng::new(11));
        queue.set_shuffle(true);
        queue.set_items(items.to_vec(), start);
        queue
    }

    #[test]
    fn clearing_empties_the_queue() {
        let mut queue = queue(&["a"], 0);
        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn an_upcoming_item_is_removed_without_touching_the_current_one() {
        let mut queue = queue(&["a", "b", "c", "d", "e"], 1);
        assert_eq!(queue.remove_upcoming(1), Some("d"));
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(upcoming(&queue), ["c", "e"]);
        assert_eq!(queue.remove_upcoming(2), None, "past the end");
        assert_eq!(queue.len(), 4);
        // The items before the current one are still there for "previous".
        assert_eq!(queue.previous(), Some(&"a"));

        let mut shuffled = queue_with_shuffle(&["a", "b", "c", "d", "e", "f"], 2);
        let current = *shuffled.current().unwrap();
        let mut before = upcoming(&shuffled);
        let removed = shuffled.remove_upcoming(2).unwrap();
        assert_eq!(removed, before.remove(2));
        assert_eq!(shuffled.current(), Some(&current));
        assert_eq!(
            upcoming(&shuffled),
            before,
            "the rest keeps its shuffled order"
        );
        shuffled.set_shuffle(false);
        assert_eq!(shuffled.current(), Some(&current));
        assert!(!upcoming(&shuffled).contains(&removed));
    }

    #[test]
    fn clearing_the_upcoming_items_keeps_the_current_and_earlier_ones() {
        let mut queue = queue(&["a", "b", "c", "d"], 1);
        queue.clear_upcoming();
        assert_eq!(queue.current(), Some(&"b"));
        assert!(upcoming(&queue).is_empty());
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.advance(Advance::Skip), None, "nothing after it");
        assert_eq!(queue.previous(), Some(&"a"));

        let mut shuffled = queue_with_shuffle(&["a", "b", "c", "d", "e", "f"], 0);
        shuffled.advance(Advance::Skip);
        shuffled.advance(Advance::Skip);
        let current = *shuffled.current().unwrap();
        shuffled.clear_upcoming();
        assert_eq!(shuffled.len(), 3, "the two played and the current one");
        assert_eq!(shuffled.current(), Some(&current));
        assert!(upcoming(&shuffled).is_empty());
        shuffled.set_shuffle(false);
        assert_eq!(shuffled.current(), Some(&current));
        assert_eq!(shuffled.len(), 3);

        let mut last = self::queue(&["a", "b"], 1);
        let revision = last.revision();
        last.clear_upcoming();
        assert_eq!(last.revision(), revision, "nothing to clear");
    }

    #[test]
    fn upcoming_items_are_reordered_in_list_order() {
        let mut queue = queue(&["a", "b", "c", "d", "e"], 1);
        queue.move_upcoming(2, 0);
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(upcoming(&queue), ["e", "c", "d"]);
        queue.move_upcoming(0, 9);
        assert_eq!(upcoming(&queue), ["c", "d", "e"], "past the end: last");
        queue.move_upcoming(5, 0);
        assert_eq!(upcoming(&queue), ["c", "d", "e"], "nothing at 5");
        queue.move_upcoming(1, 0);
        // The list order follows, so turning shuffle on and off keeps the new order.
        queue.set_shuffle(true);
        queue.set_shuffle(false);
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(upcoming(&queue), ["d", "c", "e"]);
        assert_eq!(queue.previous(), Some(&"a"));
    }

    #[test]
    fn upcoming_items_are_reordered_with_shuffle() {
        let mut queue = queue_with_shuffle(&["a", "b", "c", "d", "e", "f"], 3);
        let current = *queue.current().unwrap();
        let mut expected = upcoming(&queue);
        queue.move_upcoming(4, 0);
        let moved = expected.remove(4);
        expected.insert(0, moved);
        assert_eq!(queue.current(), Some(&current));
        assert_eq!(upcoming(&queue), expected);
        assert_eq!(queue.advance(Advance::Ended), Some(&moved), "plays next");
    }

    #[test]
    fn a_queue_without_a_current_item_starts_with_its_first_item() {
        let mut queue: Queue<&str> = Queue::new(Rng::new(5));
        queue.restore(vec!["a", "b", "c"], vec![0, 1, 2], None);
        assert_eq!(queue.current(), None);
        assert_eq!(upcoming(&queue), ["a", "b", "c"]);
        assert_eq!(queue.upcoming_len(), 3);
        queue.insert_next("x");
        queue.push_back("z");
        assert_eq!(upcoming(&queue), ["x", "a", "b", "c", "z"]);
        assert_eq!(queue.remove_upcoming(1), Some("a"));
        queue.move_upcoming(3, 0);
        assert_eq!(upcoming(&queue), ["z", "x", "b", "c"]);
        assert_eq!(queue.previous(), None, "nothing to go back to");
        assert_eq!(queue.advance(Advance::Skip), Some(&"z"));
        assert_eq!(upcoming(&queue), ["x", "b", "c"]);

        let mut jump: Queue<&str> = Queue::new(Rng::new(5));
        jump.restore(vec!["a", "b", "c"], vec![0, 1, 2], None);
        assert_eq!(jump.jump_ahead(1), Some(&"b"));
        let mut cleared: Queue<&str> = Queue::new(Rng::new(5));
        cleared.restore(vec!["a", "b"], vec![0, 1], None);
        cleared.clear_upcoming();
        assert!(cleared.is_empty());
    }

    #[test]
    fn a_saved_queue_is_restored_and_checked() {
        let mut queue: Queue<&str> = Queue::new(Rng::new(5));
        queue.set_shuffle(true);
        queue.restore(vec!["a", "b", "c", "d"], vec![2, 0, 3, 1], Some(1));
        assert_eq!(queue.current(), Some(&"a"));
        assert_eq!(upcoming(&queue), ["d", "b"]);
        let (items, order, position) = queue.parts();
        assert_eq!(items, ["a", "b", "c", "d"]);
        assert_eq!(order, [2, 0, 3, 1]);
        assert_eq!(position, Some(1));

        // Not a permutation: the list order, from the start.
        queue.restore(vec!["a", "b", "c"], vec![0, 0, 1], Some(1));
        assert_eq!(queue.current(), Some(&"b"));
        assert_eq!(upcoming(&queue), ["c"]);

        // A shuffled order while shuffle is off: the list order, at the same item.
        let mut plain: Queue<&str> = Queue::new(Rng::new(5));
        plain.restore(vec!["a", "b", "c", "d"], vec![2, 0, 3, 1], Some(2));
        assert_eq!(plain.current(), Some(&"d"));
        assert!(upcoming(&plain).is_empty());
        plain.restore(vec!["a", "b"], vec![0, 1], Some(7));
        assert_eq!(plain.current(), None, "a position past the end");
    }

    #[test]
    fn refreshed_items_keep_their_places() {
        let mut queue = queue_with_shuffle(&["a", "b", "c", "d"], 2);
        let (before, revision) = (queue.parts().1.to_vec(), queue.revision());
        queue.refresh(|item| (*item != "b").then_some("new"));
        assert_eq!(queue.parts().0, ["new", "b", "new", "new"]);
        assert_eq!(queue.parts().1, before);
        assert_eq!(queue.current(), Some(&"new"));
        assert_eq!(queue.revision(), revision);
    }

    #[test]
    fn the_revision_changes_with_every_change() {
        let mut queue = queue(&["a", "b", "c"], 0);
        let mut last = queue.revision();
        let mut check = |queue: &Queue<&str>, what: &str| {
            assert_ne!(queue.revision(), last, "{what}");
            last = queue.revision();
        };
        queue.advance(Advance::Skip);
        check(&queue, "advance");
        queue.previous();
        check(&queue, "previous");
        queue.push_back("d");
        check(&queue, "push back");
        queue.insert_next("e");
        check(&queue, "insert next");
        queue.move_upcoming(0, 1);
        check(&queue, "move");
        queue.remove_upcoming(0);
        check(&queue, "remove");
        queue.set_shuffle(true);
        check(&queue, "shuffle");
        queue.jump_ahead(0);
        check(&queue, "jump");
        queue.clear();
        check(&queue, "clear");
        let unchanged = queue.revision();
        queue.set_repeat(RepeatMode::All);
        assert_eq!(
            queue.revision(),
            unchanged,
            "repeat is not part of the queue"
        );
    }

    #[test]
    fn the_generator_stays_in_bounds() {
        let mut rng = Rng::new(0);
        assert_eq!(rng.below(0), 0);
        for bound in 1..50 {
            assert!(rng.below(bound) < bound);
        }
        let mut empty: [u8; 0] = [];
        rng.shuffle(&mut empty);
        let mut one = [5];
        rng.shuffle(&mut one);
        assert_eq!(one, [5]);
    }
}
