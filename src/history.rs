use std::collections::VecDeque;


/// The History object allows the user to call back previously ran commands
/// by using the up and down arrows when the prompt is focused
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct History {
	// Note: old entries in front, new ones at the back.
	entries: VecDeque<String>,
	max_size: usize,
	current_position: Option<usize>,
}
/// Setting the default value for the `max_size` field value
/// if the user omits the size.
impl Default for History {
	fn default() -> Self {
		Self {
			entries: Default::default(),
			max_size: 1000,
			current_position: Default::default(),
		}
	}
}

impl History {
	/// Append `line` as the newest entry, dropping the oldest if that exceeds
	/// `max_size`. Empty lines and repeats of the newest entry are ignored.
	pub fn add_entry(&mut self, line: String) {
		// Reset offset to newest entry
		self.current_position = None;
		// Don't add entry if last entry was same, or line was empty.
		if self.entries.back() == Some(&line) || line.is_empty() {
			return;
		}
		// Add entry to back of history
		self.entries.push_back(line);
		// Check if already have enough entries
		if self.entries.len() > self.max_size {
			// Remove oldest entry
			self.entries.pop_front();
		}
	}

	/// Change the retained entry count, discarding oldest entries past the limit.
	pub fn set_max_size(&mut self, max_size: usize) {
		self.max_size = max_size;

		while self.entries.len() > max_size {
			// Remove oldest entry
			self.entries.pop_front();
		}

		// Make sure we don't end up in an invalid position.
		self.reset_position();
	}

	/// The current entries, oldest first.
	pub fn get_entries(&self) -> &VecDeque<String> {
		&self.entries
	}

	/// Replace all entries. `max_size` and duplicate suppression still apply.
	pub fn set_entries(&mut self, entries: impl IntoIterator<Item = String>) {
		self.entries.clear();

		// Using `add_entry` will respect `max_size` and remove duplicate lines etc.
		for entry in entries.into_iter() {
			self.add_entry(entry);
		}

		self.reset_position();
	}

	/// Detach from any entry, so the next backwards step starts from the newest.
	pub fn reset_position(&mut self) {
		self.current_position = None;
	}

	/// Step one entry towards the oldest and return it, entering the history at
	/// the newest entry if not already in it. Returns `None` only when the
	/// history is empty; at the oldest entry it repeats that entry.
	pub fn search_next(&mut self) -> Option<&str> {
		let index = match self.current_position {
			Some(index) => index.saturating_sub(1),
			// `checked_sub` doubles as the empty-history guard.
			None => self.entries.len().checked_sub(1)?,
		};
		self.current_position = Some(index);
		Some(&self.entries[index])
	}

	/// Step one entry towards the newest and return it. Stepping past the newest
	/// leaves the history and returns `""`, so the caller clears the line.
	/// Returns `None` when not currently in the history.
	pub fn search_previous(&mut self) -> Option<&str> {
		let index = self.current_position?;
		// `>=` rather than `==` so an emptied history cannot index out of bounds.
		if index + 1 >= self.entries.len() {
			self.current_position = None;
			return Some("");
		}
		self.current_position = Some(index + 1);
		Some(&self.entries[index + 1])
	}
}

#[cfg(test)]
#[test]
fn test_history() {
	let mut history = History::default();

	history.add_entry("foo".into());
	history.add_entry("bar".into());
	history.add_entry("baz".into());

	for _ in 0..2 {
		// Previous will navigate nowhere.
		assert_eq!(None, history.search_previous());

		// Going back in history.
		assert_eq!(Some("baz"), history.search_next());
		assert_eq!(Some("bar"), history.search_next());
		assert_eq!(Some("foo"), history.search_next());

		// Last entry should just repeat.
		assert_eq!(Some("foo"), history.search_next());

		// Going forward.
		assert_eq!(Some("bar"), history.search_previous());
		assert_eq!(Some("baz"), history.search_previous());

		// Alternate.
		assert_eq!(Some("bar"), history.search_next());
		assert_eq!(Some("baz"), history.search_previous());

		// Back to the beginning. Should return "" once.
		assert_eq!(Some(""), history.search_previous());
		assert_eq!(None, history.search_previous());

		// Going back again.
		assert_eq!(Some("baz"), history.search_next());
		assert_eq!(Some("bar"), history.search_next());

		// Resetting the position.
		history.reset_position();
	}
}

#[cfg(test)]
#[test]
fn test_history_limit() {
	let mut history = History {
		max_size: 3,
		..Default::default()
	};

	history.add_entry("foo".into());
	history.add_entry("bar".into());
	history.add_entry("baz".into());
	history.add_entry("qux".into()); // Should remove "foo".

	assert_eq!(Some("qux"), history.search_next());
	assert_eq!(Some("baz"), history.search_next());
	assert_eq!(Some("bar"), history.search_next());
	assert_eq!(Some("bar"), history.search_next());

	history.set_max_size(2);

	assert_eq!(Some("qux"), history.search_next());
	assert_eq!(Some("baz"), history.search_next());
	assert_eq!(Some("baz"), history.search_next());
}

#[cfg(test)]
#[test]
fn test_history_reset_on_add() {
	let mut history = History::default();

	history.add_entry("foo".into());
	history.add_entry("bar".into());
	history.add_entry("baz".into());

	assert_eq!(None, history.search_previous());
	assert_eq!(Some("baz"), history.search_next());
	assert_eq!(Some("bar"), history.search_next());

	// This should reset the history position.
	history.add_entry("qux".into());

	assert_eq!(None, history.search_previous());
	assert_eq!(Some("qux"), history.search_next());
	assert_eq!(Some("baz"), history.search_next());
	assert_eq!(Some("bar"), history.search_next());
	assert_eq!(Some("foo"), history.search_next());
}

#[cfg(test)]
#[test]
fn test_history_export() {
	let mut history = History {
		max_size: 3,
		..Default::default()
	};

	assert_eq!(history.get_entries(), &VecDeque::new());

	history.add_entry("foo".into());
	history.add_entry("bar".into());
	history.add_entry("baz".into());

	assert_eq!(history.get_entries(), &["foo", "bar", "baz"]);

	history.add_entry("qux".into());

	assert_eq!(history.get_entries(), &["bar", "baz", "qux"]);

	history.set_entries(["a".to_string(), "b".to_string(), "b".to_string()]);

	assert_eq!(Some("b"), history.search_next());
	assert_eq!(Some("a"), history.search_next());
	assert_eq!(Some("a"), history.search_next());
}
