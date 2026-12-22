use std::fmt;

use anstyle::{AnsiColor, Color, Style};

const GREEN: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green)));
const RED: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red)));
const BLUE: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Blue)));
const YELLOW: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
const BOLD: Style = Style::new().bold();
const BOLD_MAGENTA: Style = Style::new()
    .fg_color(Some(Color::Ansi(AnsiColor::Magenta)))
    .bold();

pub(crate) fn green<T: fmt::Display>(text: T) -> Painted<T> {
    paint(GREEN, text)
}

pub(crate) fn red<T: fmt::Display>(text: T) -> Painted<T> {
    paint(RED, text)
}

pub(crate) fn blue<T: fmt::Display>(text: T) -> Painted<T> {
    paint(BLUE, text)
}

pub(crate) fn yellow<T: fmt::Display>(text: T) -> Painted<T> {
    paint(YELLOW, text)
}

pub(crate) fn bold<T: fmt::Display>(text: T) -> Painted<T> {
    paint(BOLD, text)
}

pub(crate) fn bold_magenta<T: fmt::Display>(text: T) -> Painted<T> {
    paint(BOLD_MAGENTA, text)
}

fn paint<T: fmt::Display>(style: Style, text: T) -> Painted<T> {
    Painted { style, text }
}

pub(crate) struct Painted<T> {
    style: Style,
    text: T,
}

impl<T: fmt::Display> fmt::Display for Painted<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}{}{}",
            self.style.render(),
            self.text,
            self.style.render_reset()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painted_text_is_wrapped_with_ansi_codes() {
        let rendered = format!("{}", green("ok"));
        assert!(
            rendered.starts_with('\u{1b}'),
            "expected an ANSI style prefix: {rendered:?}"
        );
        assert!(
            rendered.contains("ok"),
            "expected the text to be preserved: {rendered:?}"
        );
        assert!(
            rendered.matches('\u{1b}').count() >= 2,
            "expected style and reset sequences: {rendered:?}"
        );
    }
}
