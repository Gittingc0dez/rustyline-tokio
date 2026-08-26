use std::io::{self, Write};
use crossterm::{
	cursor,
	event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
	terminal::{Clear, ClearType::*},
	QueueableCommand,
};
use ansi_width::ansi_width;
use crossterm::style::{ContentStyle, PrintStyledContent};
use unicode_segmentation::UnicodeSegmentation;
use crate::{History, ReadlineError, ReadlineEvent};

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct LineState {
	// Unicode Line
	line: String,
	// Index of grapheme in line
	line_cursor_grapheme: usize,
	// Column of grapheme in line
	current_column: u16,
	// Byte offset of every grapheme start in `line`, plus a trailing sentinel equal
	// to `line.len()`. Rebuilt on each edit so cursor navigation is O(1) index math
	// instead of re-walking the whole line per keystroke.
	grapheme_offsets: Vec<usize>,
	cluster_buffer: String, // buffer for holding partial grapheme clusters as they come in
	prompt: String,
	prompt_len: u16,
	prompt_style: ContentStyle, // Style of prompt
	input_style: ContentStyle, // Style of input
	pub should_print_line_on_enter: bool, // After pressing enter, should we print the line just submitted?
	pub should_print_line_on_control_c: bool, // After pressing control_c should we print the line just cancelled?
	last_line_length: usize,
	last_line_completed: bool,
	term_size: (u16, u16),
	pub history: History,
}

impl LineState {
	pub fn new(prompt: String, term_size: (u16, u16)) -> Self {
		let prompt_len = ansi_width(&prompt) as u16;
		let mut state = Self {
			prompt,
			prompt_len,
			last_line_completed: true,
			term_size: (term_size.0.max(1), term_size.1),
			current_column: prompt_len,
			should_print_line_on_enter: true,
			should_print_line_on_control_c: true,

			..Default::default()
		};
		// Establish the sentinel-terminated offset table for the (empty) line.
		state.refresh_grapheme_offsets();
		state
	}

	/// Rebuild the grapheme-boundary offset table after any mutation of `line`.
	fn refresh_grapheme_offsets(&mut self) {
		self.grapheme_offsets.clear();
		self.grapheme_offsets
			.extend(self.line.grapheme_indices(true).map(|(byte, _)| byte));
		// Trailing sentinel lets us slice the final grapheme as offsets[i]..offsets[i+1].
		self.grapheme_offsets.push(self.line.len());
	}

	/// Number of graphemes currently in `line`.
	fn grapheme_count(&self) -> usize {
		self.grapheme_offsets.len() - 1
	}

    fn line_height(&self, pos: u16) -> u16 {
		pos / self.term_size.0 // Gets the number of lines wrapped
	}
	/// Move from a position on the line to the start
	fn move_to_beginning(&self, term: &mut impl Write, from: u16) -> io::Result<()> {
		let move_up = self.line_height(from.saturating_sub(1));
		term.queue(cursor::MoveToColumn(0))?;
		if move_up != 0 {
			term.queue(cursor::MoveUp(move_up))?;
		}
		Ok(())
	}
	/// Move from the start of the line to some position
	fn move_from_beginning(&self, term: &mut impl Write, to: u16) -> io::Result<()> {
		let line_height = self.line_height(to.saturating_sub(1));
		let line_remaining_len = to % self.term_size.0; // Get the remaining length
		if line_height != 0 {
			term.queue(cursor::MoveDown(line_height))?;
		}
		// Use absolute positioning to prevent cursor drift with async output
		term.queue(cursor::MoveToColumn(line_remaining_len))?;

		Ok(())
	}
	/// Byte offset and text of the grapheme at `index`; `None` past the end.
	fn grapheme_at(&self, index: usize) -> Option<(usize, &str)> {
		if index >= self.grapheme_count() {
			return None;
		}
		let start = self.grapheme_offsets[index];
		Some((start, &self.line[start..self.grapheme_offsets[index + 1]]))
	}

	/// The grapheme immediately left of the cursor.
	fn current_grapheme(&self) -> Option<(usize, &str)> {
		self.grapheme_at(self.line_cursor_grapheme.checked_sub(1)?)
	}

	/// The grapheme at the cursor; `None` when the cursor sits at the end.
	fn next_grapheme(&self) -> Option<(usize, &str)> {
		self.grapheme_at(self.line_cursor_grapheme)
	}

	/// Whether the grapheme at `index` is the space that separates words.
	fn is_space(&self, index: usize) -> bool {
		self.grapheme_at(index).is_some_and(|(_, grapheme)| grapheme == " ")
	}

	/// Recompute the rendered column from the cursor's grapheme index.
	fn recalculate_column(&mut self) {
		let byte = self.grapheme_offsets[self.line_cursor_grapheme];
		self.current_column = self.prompt_len + ansi_width(&self.line[0..byte]) as u16;
	}

	/// Move the cursor to an absolute grapheme index, clamped to the line's end.
	fn move_cursor_to(&mut self, index: usize) {
		self.line_cursor_grapheme = index.min(self.grapheme_count());
		self.recalculate_column();
	}

	/// Move cursor by whole unicode graphemes, either left (negative) or right (positive)
	fn move_cursor(&mut self, change: isize) {
		let index = if change >= 0 {
			self.line_cursor_grapheme.saturating_add(change as usize)
		} else {
			// `unsigned_abs` rather than `-change`, which would overflow on `isize::MIN`.
			self.line_cursor_grapheme.saturating_sub(change.unsigned_abs())
		};
		self.move_cursor_to(index);
	}

	/// Move the cursor before the first grapheme of the line.
	fn move_cursor_to_start(&mut self) {
		self.move_cursor_to(0);
	}

	/// Move the cursor past the last grapheme of the line.
	fn move_cursor_to_end(&mut self) {
		self.move_cursor_to(self.grapheme_count());
	}

	/// Grapheme index of the start of the word at or before the cursor. Any run of
	/// spaces is crossed first, so repeated calls step word by word rather than
	/// stalling on the gap between two words.
	fn previous_word_boundary(&self) -> usize {
		let mut index = self.line_cursor_grapheme;
		while index > 0 && self.is_space(index - 1) {
			index -= 1;
		}
		while index > 0 && !self.is_space(index - 1) {
			index -= 1;
		}
		index
	}

	/// Grapheme index just past the end of the word at or after the cursor.
	fn next_word_boundary(&self) -> usize {
		let count = self.grapheme_count();
		let mut index = self.line_cursor_grapheme;
		while index < count && self.is_space(index) {
			index += 1;
		}
		while index < count && !self.is_space(index) {
			index += 1;
		}
		index
	}

    fn reset_cursor(&self, term: &mut impl Write) -> io::Result<()> {
		self.move_to_beginning(term, self.current_column)
	}

    fn set_cursor(&self, term: &mut impl Write) -> io::Result<()> {
		self.move_from_beginning(term, self.current_column)
	}
	/// Clear current line
    pub fn clear(&self, term: &mut impl Write) -> io::Result<()> {
		self.move_to_beginning(term, self.current_column)?;
		term.queue(Clear(FromCursorDown))?;
		Ok(())
	}
	/// Render line
	pub fn render(&self, term: &mut impl Write) -> io::Result<()> {
		term.queue(PrintStyledContent(self.prompt_style.apply(&self.prompt)))?;
		term.queue(PrintStyledContent(self.input_style.apply(&self.line)))?;
		let line_len = self.prompt_len + ansi_width(&self.line[..]) as u16;
		self.move_to_beginning(term, line_len)?;
		self.move_from_beginning(term, self.current_column)?;
		Ok(())
	}
	/// Clear line and render
	pub fn clear_and_render(&self, term: &mut impl Write) -> io::Result<()> {
		self.clear(term)?;
		self.render(term)?;
		Ok(())
	}

    pub fn print_data(&mut self, data: &[u8], term: &mut impl Write) -> Result<(), ReadlineError> {
		self.clear(term)?;

		// If last written data was not newline, restore the cursor
		if !self.last_line_completed {
			term.queue(cursor::MoveUp(1))?
				.queue(cursor::MoveToColumn(0))?
				.queue(cursor::MoveRight(self.last_line_length.min(u16::MAX as usize) as u16))?;
		}

		// Write data in a way that newlines also act as carriage returns
		for line in data.split_inclusive(|b| *b == b'\n') {
			term.write_all(line)?;
			term.queue(cursor::MoveToColumn(0))?;
		}

		self.last_line_completed = data.ends_with(b"\n"); // Set whether data ends with newline

		// If data does not end with newline, save the cursor and write newline for prompt
		// Usually data does end in newline due to the buffering of SharedWriter, but sometimes it may not (i.e. if .flush() is called)
		if !self.last_line_completed {
			// Borrow the bytes when they are valid UTF-8, which is the common case;
			// only malformed output pays for the lossy copy.
			self.last_line_length += match std::str::from_utf8(data) {
				Ok(text) => ansi_width(text),
				Err(_) => ansi_width(&String::from_utf8_lossy(data)),
			};
			// Make sure that last_line_length wraps around when doing multiple writes
			if self.last_line_length >= self.term_size.0 as usize {
				self.last_line_length %= self.term_size.0 as usize;
				writeln!(term)?;
			}
			writeln!(term)?; // Move to beginning of line and make new line
		} else {
			self.last_line_length = 0;
		}

		term.queue(cursor::MoveToColumn(0))?;

		self.render(term)?;
		Ok(())
	}

    pub fn print(&mut self, string: &str, term: &mut impl Write) -> Result<(), ReadlineError> {
		self.print_data(string.as_bytes(), term)?;
		Ok(())
	}

	/// Set the style applied to the prompt. Takes effect on the next render.
	pub fn set_prompt_style(&mut self, style: ContentStyle) {
		self.prompt_style = style;
	}

	/// Set the style applied to the user's input. Takes effect on the next render.
	pub fn set_input_style(&mut self, style: ContentStyle) {
		self.input_style = style;
	}

    pub fn update_prompt(
		&mut self,
		prompt: &str,
		term: &mut impl Write,
	) -> Result<(), ReadlineError> {
		self.clear(term)?;
		self.prompt.clear();
		self.prompt.push_str(prompt);
		self.prompt_len = ansi_width(&self.prompt) as u16;
		// The prompt width shifts every column on the line.
		self.recalculate_column();
		self.render(term)?;
		term.flush()?;
		Ok(())
	}

    pub fn handle_event(
		&mut self,
		event: Event,
		term: &mut impl Write,
	) -> Result<Option<ReadlineEvent>, ReadlineError> {
		match event {
			Event::Key(KeyEvent {
				code,
				modifiers: KeyModifiers::CONTROL,
				kind: KeyEventKind::Press,
				..
			}) => self.handle_control_key(code, term),
			// Every other modifier combination (None, Shift, Control+Alt) shares one
			// path: the match cannot express combined `KeyModifiers`, and Control+Alt
			// reaches special symbols on many international keyboard layouts.
			Event::Key(KeyEvent {
				code,
				kind: KeyEventKind::Press,
				..
			}) => self.handle_key(code, term),
			Event::Resize(x, y) => {
				// Width feeds a division in `line_height`, so zero is never accepted.
				self.term_size = (x.max(1), y);
				self.clear_and_render(term)?;
				Ok(None)
			}
			_ => Ok(None),
		}
	}

	/// Keys pressed with Control held: editing shortcuts, word motion, and the
	/// Eof and Interrupt signals.
	fn handle_control_key(
		&mut self,
		code: KeyCode,
		term: &mut impl Write,
	) -> Result<Option<ReadlineEvent>, ReadlineError> {
		match code {
			// End of transmission (CTRL-D)
			KeyCode::Char('d') => {
				writeln!(term)?;
				self.clear(term)?;
				return Ok(Some(ReadlineEvent::Eof));
			}
			// End of text (CTRL-C)
			KeyCode::Char('c') => {
				if self.should_print_line_on_control_c {
					self.print(&format!("{}{}", self.prompt, self.line), term)?;
				}

				self.line.clear();
				self.refresh_grapheme_offsets();
				self.move_cursor_to_start();
				self.clear_and_render(term)?;
				return Ok(Some(ReadlineEvent::Interrupted));
			}
			// Clear all
			KeyCode::Char('l') => {
				term.queue(Clear(All))?.queue(cursor::MoveTo(0, 0))?;
				self.clear_and_render(term)?;
			}
			// Clear to start
			KeyCode::Char('u') => {
				if let Some((pos, grapheme)) = self.current_grapheme() {
					let end = pos + grapheme.len();
					self.line.drain(0..end);
					self.refresh_grapheme_offsets();
					self.move_cursor_to_start();
					self.clear_and_render(term)?;
				}
			}
			// Clear last word
			KeyCode::Char('w') => {
				let word_start = self.previous_word_boundary();
				let start = self.grapheme_offsets[word_start];
				let end = self.grapheme_offsets[self.line_cursor_grapheme];
				self.line.drain(start..end);
				self.refresh_grapheme_offsets();
				// The removed graphemes ran from `word_start` up to the cursor, so the
				// cursor lands exactly on `word_start` in the shortened line.
				self.move_cursor_to(word_start);
				self.clear_and_render(term)?;
			}
			// Move to beginning
			#[cfg(feature = "emacs")]
			KeyCode::Char('a') => {
				self.reset_cursor(term)?;
				self.move_cursor_to_start();
				self.set_cursor(term)?;
			}
			// Move to end
			#[cfg(feature = "emacs")]
			KeyCode::Char('e') => {
				self.reset_cursor(term)?;
				self.move_cursor_to_end();
				self.set_cursor(term)?;
			}
			// Move cursor left to previous word
			KeyCode::Left => {
				self.reset_cursor(term)?;
				let target = self.previous_word_boundary();
				self.move_cursor_to(target);
				self.set_cursor(term)?;
			}
			// Move cursor right to next word
			KeyCode::Right => {
				self.reset_cursor(term)?;
				let target = self.next_word_boundary();
				self.move_cursor_to(target);
				self.set_cursor(term)?;
			}
			_ => {}
		}
		Ok(None)
	}

	/// Keys pressed without Control: text entry, deletion, and plain navigation.
	fn handle_key(
		&mut self,
		code: KeyCode,
		term: &mut impl Write,
	) -> Result<Option<ReadlineEvent>, ReadlineError> {
		match code {
			KeyCode::Enter => {
				// Print line so you can see what commands you've typed
				if self.should_print_line_on_enter {
					self.print(&format!("{}{}\n", self.prompt, self.line), term)?;
				}

				// Take line
				let line = std::mem::take(&mut self.line);
				self.refresh_grapheme_offsets();

				// Render new line from beginning
				self.move_cursor_to_start();
				self.clear_and_render(term)?;
				self.history.reset_position();

				// Return line
				return Ok(Some(ReadlineEvent::Line(line)));
			}
			// Delete character from line
			KeyCode::Backspace => {
				if let Some((pos, grapheme)) = self.current_grapheme() {
					self.clear(term)?;

					let end = pos + grapheme.len();
					self.line.replace_range(pos..end, "");
					self.refresh_grapheme_offsets();
					self.move_cursor(-1);

					self.render(term)?;
				}
			}
			KeyCode::Delete => {
				if let Some((pos, grapheme)) = self.next_grapheme() {
					self.clear(term)?;

					let end = pos + grapheme.len();
					self.line.replace_range(pos..end, "");
					self.refresh_grapheme_offsets();

					self.render(term)?;
				}
			}
			KeyCode::Left => {
				self.reset_cursor(term)?;
				self.move_cursor(-1);
				self.set_cursor(term)?;
			}
			KeyCode::Right => {
				self.reset_cursor(term)?;
				self.move_cursor(1);
				self.set_cursor(term)?;
			}
			KeyCode::Home => {
				self.reset_cursor(term)?;
				self.move_cursor_to_start();
				self.set_cursor(term)?;
			}
			KeyCode::End => {
				self.reset_cursor(term)?;
				self.move_cursor_to_end();
				self.set_cursor(term)?;
			}
			KeyCode::Up => {
				// Step towards older entries, replacing the line if one is found.
				if let Some(entry) = self.history.search_next() {
					self.line.clear();
					self.line.push_str(entry);
					self.refresh_grapheme_offsets();
					self.clear(term)?;
					self.move_cursor_to_end();
					self.render(term)?;
				}
			}
			KeyCode::Down => {
				// Step towards newer entries, replacing the line if one is found.
				if let Some(entry) = self.history.search_previous() {
					self.line.clear();
					self.line.push_str(entry);
					self.refresh_grapheme_offsets();
					self.clear(term)?;
					self.move_cursor_to_end();
					self.render(term)?;
				}
			}
			// Add character to line and output
			KeyCode::Char(c) => {
				self.clear(term)?;
				let prev_len = self.cluster_buffer.graphemes(true).count();
				self.cluster_buffer.push(c);
				let new_len = self.cluster_buffer.graphemes(true).count();

				let (g_pos, g_str) = self.current_grapheme().unwrap_or((0, ""));
				let pos = g_pos + g_str.len();

				self.line.insert(pos, c);
				self.refresh_grapheme_offsets();

				if prev_len != new_len {
					self.move_cursor(1);
					if prev_len > 0
						&& let Some((pos, str)) =
							self.cluster_buffer.grapheme_indices(true).next()
					{
						let len = str.len();
						self.cluster_buffer.replace_range(pos..len, "");
					}
				}
				self.render(term)?;
			}
			_ => {}
		}
		Ok(None)
	}
}

#[cfg(test)]
#[test]
fn grapheme_offsets_stay_consistent() {
	let mut state = LineState::new(String::new(), (80, 24));
	// Cover ASCII, combining marks, multi-codepoint emoji, flag clusters, and empty.
	for sample in ["abc", "h\u{00e9}llo", "a\u{1f600}b", "\u{1f1fa}\u{1f1f8}x", ""] {
		state.line = sample.to_string();
		state.refresh_grapheme_offsets();

		let expected: Vec<usize> = sample
			.grapheme_indices(true)
			.map(|(byte, _)| byte)
			.chain(std::iter::once(sample.len()))
			.collect();

		assert_eq!(state.grapheme_offsets, expected, "offsets mismatch for {sample:?}");
		assert_eq!(state.grapheme_count(), sample.graphemes(true).count());
	}
}

#[cfg(test)]
#[test]
fn default_style_renders_without_escapes() {
	let mut state = LineState::new("> ".to_string(), (80, 24));
	state.line = "hello".to_string();
	state.refresh_grapheme_offsets();

	let mut out = Vec::new();
	state.render(&mut out).expect("render into a Vec cannot fail");

	// With no style set, `PrintStyledContent` emits the content untouched, so the
	// prompt and line must appear as one contiguous run with nothing spliced between.
	let needle = b"> hello";
	assert!(
		out.windows(needle.len()).any(|w| w == needle),
		"default render inserted escapes into the prompt/line run"
	);
}

#[cfg(test)]
#[test]
fn styled_input_wraps_line_in_escapes() {
	use crossterm::style::{Color, Stylize};

	let mut state = LineState::new("> ".to_string(), (80, 24));
	state.line = "hello".to_string();
	state.refresh_grapheme_offsets();
	state.set_input_style(ContentStyle::default().with(Color::Green));

	let mut out = Vec::new();
	state.render(&mut out).expect("render into a Vec cannot fail");

	// The style escape now sits between prompt and line, breaking the contiguous run,
	// but both halves survive intact.
	assert!(!out.windows(7).any(|w| w == b"> hello"), "input style was not applied");
	assert!(out.windows(2).any(|w| w == b"> "), "prompt missing from styled render");
	assert!(out.windows(5).any(|w| w == b"hello"), "line missing from styled render");
}

#[cfg(test)]
#[test]
fn word_motion_uses_grapheme_indices_not_byte_offsets() {
	// Each accented grapheme is two bytes, so byte offsets and grapheme indices
	// diverge here — exactly the case the old `grapheme_indices` arithmetic mixed up.
	let mut state = LineState::new(String::new(), (80, 24));
	state.line = "héllo wörld".to_string();
	state.refresh_grapheme_offsets();
	state.move_cursor_to_end();

	assert_eq!(state.line_cursor_grapheme, 11, "11 graphemes");
	assert_eq!(state.line.len(), 13, "but 13 bytes");

	// One word back lands on the 'w' of "wörld", grapheme index 6 (byte 7).
	assert_eq!(state.previous_word_boundary(), 6);

	state.move_cursor_to_start();
	// One word forward lands on the space after "héllo", grapheme index 5 (byte 6).
	assert_eq!(state.next_word_boundary(), 5);
}

#[cfg(test)]
#[test]
fn control_w_deletes_whole_word_and_leaves_cursor_at_its_start() {
	let mut state = LineState::new("> ".to_string(), (80, 24));
	state.line = "héllo wörld".to_string();
	state.refresh_grapheme_offsets();
	state.move_cursor_to_end();

	let mut out = Vec::new();
	state
		.handle_control_key(KeyCode::Char('w'), &mut out)
		.expect("ctrl-w should not fail");

	assert_eq!(state.line, "héllo ");
	assert_eq!(state.line_cursor_grapheme, 6);
}

#[cfg(test)]
#[test]
fn resize_to_zero_width_does_not_panic() {
	let mut state = LineState::new("> ".to_string(), (80, 24));
	let mut out = Vec::new();

	// A zero-width resize would make `line_height`'s division panic if it reached the field.
	state
		.handle_event(Event::Resize(0, 24), &mut out)
		.expect("resize handling should not fail");

	assert_eq!(state.term_size.0, 1, "zero width must be clamped to 1");
}
