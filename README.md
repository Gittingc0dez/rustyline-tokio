# rustyline-tokio
[![Docs](https://docs.rs/rustyline-tokio/badge.svg)](https://docs.rs/rustyline-tokio)
[![](https://img.shields.io/crates/v/rustyline-tokio.svg)](https://crates.io/crates/rustyline-tokio)
![](https://tokei.rs/b1/github/Gittingc0dez/rustyline-tokio?category=code)

A minimal readline with multiline and async support using tokio.

A re-write of [`rustyline-async`](https://crates.io/crates/rustyline-async) that
swaps the `futures` and `async-std` based dependencies for `tokio` equivalents.
Originally inspired by [`rustyline`](https://crates.io/crates/rustyline),
[`async-readline`](https://crates.io/crates/async-readline), &
`termion-async-input`. Built using
[`crossterm`](https://crates.io/crates/crossterm).

## Features

 * Works on all platforms supported by `crossterm`.
 * Full Unicode Support (Including Grapheme Clusters)
 * Multiline Editing
 * History + Saving/Loading APIs
 * Ctrl-C, Ctrl-D are returned as `Ok(Interrupt)` and `Ok(Eof)` `ReadlineEvent`s.
 * Ctrl-U to clear line before cursor
 * Ctrl-left & right to move to next or previous whitespace
 * Home/Ctrl-A and End/Ctrl-E to jump to the start and end of the input (Ctrl-A & Ctrl-E can be toggled off by disabling the "emacs" feature)
 * Ctrl-L clear screen
 * Ctrl-W delete until previous space
 * Extensible design based on `crossterm`'s `event-stream` feature
 * Replaced future and std async based crates with tokio crate alternatives
 * Caller-selectable prompt and input colors

Feel free to PR to add more features!

## Colors

The prompt and the input line are styled independently with `crossterm`'s
`ContentStyle`, re-exported from this crate so you don't need a direct
`crossterm` dependency. Both default to unstyled, which emits no escape
sequences at all.

```rust
use rustyline_tokio::{Color, ContentStyle, Readline, Stylize};

let (mut rl, mut stdout) = Readline::builder("> ")
    .input_style(ContentStyle::default().with(Color::Green))
    .prompt_style(ContentStyle::default().bold())
    .max_history(500)
    .build()?;
```

Styles can also be changed on a live `Readline` with `set_input_style` and
`set_prompt_style`, which re-render immediately.

## Example:
```
cargo run --example readline
```

![rustyline-async](https://i.imgur.com/Ei2bzgu.gif)

## License

Licensed under either of

 * Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
   http://www.apache.org/licenses/LICENSE-2.0)
 * MIT license ([LICENSE-MIT](LICENSE-MIT) or
   http://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
