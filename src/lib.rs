//! The `rustyline-tokio` library is a re-write of `rustyline-async`, complete with
//! updated crate imports, replacing the outdated crates the original `rustyline-async` used.
//!
//! Usage
//! =====
//!
//! - Call [`Readline::new()`] to create a [`Readline`] instance and associated
//!   [`SharedWriter`].
//!
//! - Call [`Readline::readline()`] (most likely in a loop) to receive a line
//!   of input from the terminal.  The user entering the line can edit their
//!   input using the key bindings listed under "Input Editing" below.
//!
//! - After receiving a line from the user, if you wish to add it to the
//!   history (so that the user can retrieve it while editing a later line),
//!   call [`Readline::add_history_entry()`].
//!
//! - Lines written to the associated `SharedWriter` while `readline()` is in
//!   progress will be output to the screen above the input line.
//!
//! - When done, call [`Readline::flush()`] to ensure that all lines written to
//!   the `SharedWriter` are output.
//!
//! Input Editing
//! =============
//!
//! While entering text, the user can edit and navigate through the current
//! input line with the following key bindings:
//!
//! - Left, Right: Move cursor left/right
//! - Up, Down: Scroll through input history
//! - Ctrl-W: Erase the input from the cursor to the previous whitespace
//! - Ctrl-U: Erase the input before the cursor
//! - Ctrl-L: Clear the screen
//! - Ctrl-Left / Ctrl-Right: Move to previous/next whitespace
//! - Home: Jump to the start of the line
//!     - When the "emacs" feature (on by default) is enabled, Ctrl-A has the
//!       same effect.
//! - End: Jump to the end of the line
//!     - When the "emacs" feature (on by default) is enabled, Ctrl-E has the
//!       same effect.
//! - Ctrl-D: Send an `Eof` event
//! - Ctrl-C: Send an `Interrupt` event

use std::{
	collections::VecDeque,
	io::{stdout, BufWriter, Error, Stdout, Write},
	pin::Pin,
	task::{ready, Context, Poll},
};

use crossterm::{
	event::EventStream,
	terminal::{
		self,
		disable_raw_mode,
		Clear
	},
	QueueableCommand
};
use tokio_stream::StreamExt;
use tokio::{io::AsyncWrite, sync::mpsc::{self, Receiver, error::TrySendError}};
use tokio_util::sync::PollSender;
use bytes::BytesMut;
use thiserror::Error;
mod history;
mod line;
use history::History;
use line::LineState;

/// Styling types re-exported from `crossterm`, so callers can set prompt and
/// input colors without taking a direct dependency on it.
///
/// `Stylize` is what gives [`ContentStyle`] its `.green()` / `.bold()` helpers.
pub use crossterm::style::{Attribute, Color, ContentStyle, Stylize};

/// Error returned from [`readline()`][Readline::readline].  Such errors
/// generally require specific procedures to recover from.
#[derive(Debug, Error)]
pub enum ReadlineError {
	/// An internal I/O error occurred
	#[error(transparent)]
	IO(#[from] Error),
	/// `readline()` was called after the [`SharedWriter`] was dropped and
	/// everything written to the `SharedWriter` was already output
	#[error("line writers closed")]
	Closed,
}

/// Events emitted by [`Readline::readline()`]
#[derive(Debug)]
pub enum ReadlineEvent {
	/// The user entered a line of text
	Line(String),
	/// The user pressed Ctrl-D
	Eof,
	/// The user pressed Ctrl-C
	Interrupted,
}

/// Clonable object that implements [`Write`][std::io::Write] and
/// [`AsyncWrite`][futures::io::AsyncWrite] and allows for sending data to the
/// terminal without messing up the readline.
///
/// A `SharedWriter` instance is obtained by calling [`Readline::new()`], which
/// also returns a [`Readline`] instance associated with the writer.
///
/// Data written to a `SharedWriter` is only output when a line feed (`'\n'`)
/// has been written and either [`Readline::readline()`] or
/// [`Readline::flush()`] is executing on the associated `Readline` instance.

#[pin_project::pin_project]
pub struct SharedWriter {
    #[pin]
    buffer: BytesMut,
    sender: PollSender<BytesMut>,
}

impl Clone for SharedWriter {
    fn clone(&self) -> Self {
        Self {
            buffer: BytesMut::new(),
            sender: self.sender.clone(),
        }
    }
}

impl AsyncWrite for SharedWriter {

    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8])
                  -> Poll<std::io::Result<usize>>
    {
        let mut this = self.project();
        this.buffer.extend_from_slice(buf);
        if !this.buffer.ends_with(b"\n") {
            return Poll::Ready(Ok(buf.len()));
        }
        ready!(this.sender.poll_reserve(cx))
            .map_err(|_| Error::other("receiver closed"))?;
        let payload = std::mem::take(&mut *this.buffer);
        this.sender.send_item(payload)
            .map_err(|_| Error::other("receiver closed"))?;
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>)
                  -> Poll<std::io::Result<()>>
    {
        let mut this = self.project();
        if this.buffer.is_empty() { return Poll::Ready(Ok(())); }
        ready!(this.sender.poll_reserve(cx))
            .map_err(|_| Error::other("receiver closed"))?;
        let payload = std::mem::take(&mut *this.buffer);
        this.sender.send_item(payload)
            .map_err(|_| Error::other("receiver closed"))?;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>)
                     -> Poll<std::io::Result<()>>
    { Poll::Ready(Ok(())) }
}

impl Write for SharedWriter {
    // Sync entry point used by `writeln!` and `log` sinks. Buffers until a line
    // feed, then hands the whole line to the channel without blocking the caller.
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        if self.buffer.ends_with(b"\n") {
            self.try_flush_buffer()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.try_flush_buffer()
    }
}

impl SharedWriter {
    // Send the buffered line over the channel without awaiting. On a full channel
    // the payload is kept in `buffer` so no output is lost; it retries on the next
    // write or flush.
    fn try_flush_buffer(&mut self) -> std::io::Result<()> {
        let payload = std::mem::take(&mut self.buffer);
        let Some(sender) = self.sender.get_ref() else {
            return Err(Error::other("receiver closed"));
        };
        match sender.try_send(payload) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(payload)) => {
                self.buffer = payload;
                Ok(())
            }
            Err(TrySendError::Closed(_)) => Err(Error::other("receiver closed")),
        }
    }
}

/// Builder for a [`Readline`] and its associated [`SharedWriter`].
///
/// Obtained from [`Readline::builder()`]. Every setting has a default, so only
/// the ones you care about need to be named:
///
/// ```no_run
/// use rustyline_tokio::{Color, ContentStyle, Readline, Stylize};
///
/// # fn main() -> Result<(), rustyline_tokio::ReadlineError> {
/// let (mut rl, mut stdout) = Readline::builder("> ")
///     .input_style(ContentStyle::default().with(Color::Green))
///     .prompt_style(ContentStyle::default().bold())
///     .max_history(500)
///     .build()?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct ReadlineBuilder {
	prompt: String,
	input_style: ContentStyle,
	prompt_style: ContentStyle,
	max_history: usize,
	should_print_line_on_enter: bool,
	should_print_line_on_control_c: bool,
	channel_capacity: usize,
}

impl Default for ReadlineBuilder {
	fn default() -> Self {
		Self {
			prompt: String::new(),
			input_style: ContentStyle::default(),
			prompt_style: ContentStyle::default(),
			max_history: 1000,
			should_print_line_on_enter: true,
			should_print_line_on_control_c: true,
			channel_capacity: 500,
		}
	}
}

impl ReadlineBuilder {
	/// Set the prompt rendered to the left of the input.
	pub fn prompt(mut self, prompt: &str) -> Self {
		self.prompt.clear();
		self.prompt.push_str(prompt);
		self
	}

	/// Set the style applied to the user's input. Defaults to the terminal's own
	/// colors, in which case no escape sequences are emitted at all.
	pub fn input_style(mut self, style: ContentStyle) -> Self {
		self.input_style = style;
		self
	}

	/// Set the style applied to the prompt. Defaults to the terminal's own colors.
	pub fn prompt_style(mut self, style: ContentStyle) -> Self {
		self.prompt_style = style;
		self
	}

	/// Set the maximum number of history entries retained. Defaults to 1000.
	pub fn max_history(mut self, max_size: usize) -> Self {
		self.max_history = max_size;
		self
	}

	/// Set whether the input line remains on screen after Enter and after Ctrl-C.
	/// Both default to `true`. See [`Readline::should_print_line_on()`].
	pub fn print_line_on(mut self, enter: bool, control_c: bool) -> Self {
		self.should_print_line_on_enter = enter;
		self.should_print_line_on_control_c = control_c;
		self
	}

	/// Set how many lines the [`SharedWriter`] channel buffers before writes start
	/// deferring. Defaults to 500. A capacity of 0 is raised to 1, since the
	/// underlying channel rejects it.
	pub fn channel_capacity(mut self, capacity: usize) -> Self {
		self.channel_capacity = capacity;
		self
	}

	/// Enable raw mode, render the initial prompt, and produce the pair.
	pub fn build(self) -> Result<(Readline, SharedWriter), ReadlineError> {
		let (sender, line_receiver) = mpsc::channel(self.channel_capacity.max(1));
		// Query the size before enabling raw mode, so a failure here leaves the
		// terminal untouched rather than stuck in raw mode.
		let term_size = terminal::size()?;
		terminal::enable_raw_mode()?;

		let mut line = LineState::new(self.prompt, term_size);
		line.set_prompt_style(self.prompt_style);
		line.set_input_style(self.input_style);
		line.history.set_max_size(self.max_history);
		line.should_print_line_on_enter = self.should_print_line_on_enter;
		line.should_print_line_on_control_c = self.should_print_line_on_control_c;

		let mut readline = Readline {
			raw_term: BufWriter::new(stdout()),
			event_stream: EventStream::new(),
			line_receiver,
			line,
		};
		readline.line.render(&mut readline.raw_term)?;
		readline.raw_term.queue(terminal::EnableLineWrap)?;
		readline.raw_term.flush()?;
		Ok((readline, SharedWriter {
			sender: PollSender::new(sender),
			buffer: BytesMut::new(),
		}))
	}
}

/// Structure for reading lines of input from a terminal while lines are output
/// to the terminal concurrently.
///
/// Terminal input is retrieved by calling [`Readline::readline()`], which
/// returns each complete line of input once the user presses Enter.
///
/// Each `Readline` instance is associated with one or more [`SharedWriter`]
/// instances.  Lines written to an associated `SharedWriter` are output while
/// retrieving input with `readline()` or by calling
/// [`flush()`][Readline::flush].
#[derive(Debug)]
pub struct Readline {
	raw_term: BufWriter<Stdout>, // Buffered handle to the terminal we render to
	event_stream: EventStream, // Stream of events
	line_receiver: Receiver<BytesMut>,
	line: LineState, // Current line
}

impl Readline {
	/// Create a new `Readline` instance with an associated [`SharedWriter`],
	/// using default settings.
	///
	/// Equivalent to `Readline::builder(&prompt).build()`. Use
	/// [`builder()`][Readline::builder] to configure styling, history size, or
	/// channel capacity before the first render.
    pub fn new(prompt: String) -> Result<(Self, SharedWriter), ReadlineError> {
		ReadlineBuilder { prompt, ..Default::default() }.build()
    }

	/// Start configuring a `Readline` with the given prompt.
	///
	/// Prefer this over [`new()`][Readline::new] when any setting differs from the
	/// default, since the builder applies everything before the prompt is first
	/// rendered — the setters below repaint a prompt that is already on screen.
	pub fn builder(prompt: &str) -> ReadlineBuilder {
		ReadlineBuilder::default().prompt(prompt)
	}

	/// Change the prompt, repainting immediately.
	pub fn update_prompt(&mut self, prompt: &str) -> Result<(), ReadlineError> {
		self.line.update_prompt(prompt, &mut self.raw_term)?;
		Ok(())
	}

	/// Change the style applied to the user's input, repainting immediately.
	pub fn set_input_style(&mut self, style: ContentStyle) -> Result<(), ReadlineError> {
		self.line.set_input_style(style);
		self.line.clear_and_render(&mut self.raw_term)?;
		self.raw_term.flush()?;
		Ok(())
	}

	/// Change the style applied to the prompt, repainting immediately.
	pub fn set_prompt_style(&mut self, style: ContentStyle) -> Result<(), ReadlineError> {
		self.line.set_prompt_style(style);
		self.line.clear_and_render(&mut self.raw_term)?;
		self.raw_term.flush()?;
		Ok(())
	}

	/// Clear the screen
	pub fn clear(&mut self) -> Result<(), ReadlineError> {
		self.raw_term.queue(Clear(terminal::ClearType::All))?;
		self.line.clear_and_render(&mut self.raw_term)?;
		self.raw_term.flush()?;
		Ok(())
	}

	/// Set maximum history length.  The default length is 1000.
	pub fn set_max_history(&mut self, max_size: usize) {
		self.line.history.set_max_size(max_size);
	}

	/// Set whether the input line should remain on the screen after
	/// events.
	///
	/// If `enter` is true, then when the user presses "Enter", the prompt
	/// and the text they entered will remain on the screen, and the cursor
	/// will move to the next line.  If `enter` is false, the prompt &
	/// input will be erased instead.
	///
	/// `control_c` similarly controls the behavior for when the user
	/// presses Ctrl-C.
	///
	/// The default value for both settings is `true`.
	pub fn should_print_line_on(&mut self, enter: bool, control_c: bool) {
		self.line.should_print_line_on_enter = enter;
		self.line.should_print_line_on_control_c = control_c;
	}

	/// Flush all buffered writer output to the terminal and erase the prompt string.
    pub fn flush(&mut self) -> Result<(), ReadlineError> {
        while let Ok(buf) = self.line_receiver.try_recv() {
            self.line.print_data(&buf, &mut self.raw_term)?;
        }
        self.line.clear(&mut self.raw_term)?;
        self.raw_term.flush()?;
        Ok(())
    }

    /// Polling function for readline, manages all input and output.
    /// Now leverages 
    pub async fn readline(&mut self) -> Result<ReadlineEvent, ReadlineError> {
        loop {
            tokio::select! {
                  event = self.event_stream.next() => match event {
                      Some(Ok(event)) => {
                          match self.line.handle_event(event, &mut self.raw_term) {
                              Ok(Some(ev)) => {
                                  self.raw_term.flush()?;
                                  return Ok(ev);
                              }
                              Ok(None) => self.raw_term.flush()?,
                              Err(e) => return Err(e),
                          }
                      }
                      Some(Err(e)) => return Err(e.into()),
                      None => return Err(ReadlineError::Closed)
                  },
                  buf = self.line_receiver.recv() => match buf {
                      Some(buf) => {
                          self.line.print_data(&buf, &mut self.raw_term)?;
                          self.raw_term.flush()?;
                      }
                      None => return Err(ReadlineError::Closed),
                  },
              }
        }
    }
	/// Add a line to the input history.
	///
	/// Empty lines, and repeats of the newest entry, are ignored.
	pub fn add_history_entry(&mut self, entry: String) {
		self.line.history.add_entry(entry);
	}

	/// Returns the entries of the history in the order they were added in.
	pub fn get_history_entries(&self) -> &VecDeque<String> {
		self.line.history.get_entries()
	}

	/// Replaces the current history.
	pub fn set_history_entries(&mut self, entries: impl IntoIterator<Item = String>) {
		self.line.history.set_entries(entries);
	}

	/// Clears the current history.
	pub fn clear_history(&mut self) {
		self.set_history_entries([]);
	}
}

impl Drop for Readline {
	fn drop(&mut self) {
		let _ = disable_raw_mode();
	}
}
