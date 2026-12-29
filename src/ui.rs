//! Prompts, progress and messages. Everything draws inline, so scrollback survives.
//! Without a terminal (CI, pipes) prompts take their defaults and progress becomes plain lines.
use crate::proc;
use crate::project::foam_home;
use anyhow::{Context, Result, bail};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::{cursor, execute, terminal};
use ratatui::layout::Position;
use ratatui::prelude::{CrosstermBackend, IntoCrossterm};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Read, Write, stderr, stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The colour of foam's icon, or the closest one the terminal has.
static ACCENT: LazyLock<Color> = LazyLock::new(|| {
    let var = |name| std::env::var(name).unwrap_or_default();
    if cfg!(windows) || ["truecolor", "24bit"].contains(&var("COLORTERM").as_str()) {
        Color::Rgb(244, 63, 94)
    } else if var("TERM").contains("256") {
        Color::Indexed(197)
    } else {
        Color::Magenta
    }
});
/// Fainter than normal text on any background, unlike a fixed grey.
const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ROWS: usize = 9;

static YES: OnceLock<bool> = OnceLock::new();
/// Set while foam writes for GitHub Actions. Holds the finished steps and what to say about them.
static CI: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();

pub fn init(yes: bool) {
    let _ = YES.set(yes);
    // Old Windows consoles print colour codes as text until somebody switches them on.
    #[cfg(windows)]
    ratatui::crossterm::ansi_support::supports_ansi();
    // Drawing hides the cursor; bring it back when the user stops a step with Ctrl+C.
    let _ = ctrlc::set_handler(|| {
        crate::proc::stop();
        restore();
        std::process::exit(130);
    });
}

/// Writes for GitHub Actions from here on: one folded group per step, annotations, and no questions.
pub fn ci() {
    let _ = CI.set(Mutex::default());
}

/// A message GitHub shows on the page of the run. A line break would end it early.
fn annotation(level: &str, s: &str) -> String {
    format!("::{level}::{}", s.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A"))
}

/// Puts Markdown and the duration of every step on the page of the run.
pub fn summary(markdown: &str) -> Result<()> {
    let (Some(steps), Some(file)) = (CI.get(), std::env::var_os("GITHUB_STEP_SUMMARY")) else { return Ok(()) };
    let rows: String = steps.lock().unwrap().iter().map(|(title, time)| format!("| {title} | {time} |\n")).collect();
    let mut file = File::options().append(true).create(true).open(file)?;
    Ok(writeln!(file, "{markdown}\n\n| Step | Time |\n| --- | --- |\n{rows}")?)
}

fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(stdout(), cursor::Show);
}

/// A terminal that says it can only print text.
fn dumb() -> bool {
    std::env::var_os("TERM").is_some_and(|t| t == "dumb")
}

/// Whether somebody is watching: foam then draws, and otherwise prints plain lines.
fn tty() -> bool {
    let plain = YES.get() == Some(&true) || CI.get().is_some() || std::env::var_os("CI").is_some() || dumb();
    stdout().is_terminal() && !plain
}

/// Whether foam may ask questions.
pub fn interactive() -> bool {
    tty() && std::io::stdin().is_terminal()
}

/// The first symbol, or the second one where fonts only have a few: old Windows consoles and the Linux console.
fn symbol(full: &'static str, simple: &'static str) -> &'static str {
    static FULL: LazyLock<bool> = LazyLock::new(|| {
        let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        if cfg!(windows) { ["WT_SESSION", "TERM_PROGRAM", "TERM", "TERMINAL_EMULATOR", "ConEmuPID"].into_iter().any(set) } else { std::env::var_os("TERM").is_none_or(|t| t != "linux") }
    });
    if *FULL || !tty() { full } else { simple }
}

fn colours() -> bool {
    stdout().is_terminal() && !dumb() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Styled text for `println!`. Plain when NO_COLOR is set or the output goes to a file.
fn ink(s: impl std::fmt::Display, style: Style) -> String {
    if colours() { style.into_crossterm().apply(s).to_string() } else { s.to_string() }
}

/// Shows what is in backticks as a command.
fn rich(s: &str) -> String {
    if !colours() || s.matches('`').count() % 2 == 1 {
        return s.into();
    }
    s.split('`').enumerate().map(|(i, part)| if i % 2 == 1 { ink(part, Style::new().fg(*ACCENT)) } else { part.into() }).collect()
}

/// Terminal cells the text takes.
fn columns(s: &str) -> usize {
    Span::raw(s).width()
}

/// Columns of the terminal.
fn full_width() -> usize {
    terminal::size().map_or(80, |(c, _)| if c == 0 { 80 } else { c.into() })
}

/// Columns for text, next to the guide line on the left. Very long lines are hard to read, so there is a limit.
fn width() -> usize {
    full_width().clamp(24, 110) - 4
}

/// Breaks text between words. A word that is too long stays whole, so that paths can still be copied.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in s.split(' ') {
        match lines.last_mut() {
            Some(line) if line.is_empty() => line.push_str(word),
            Some(line) if columns(line) + 1 + columns(word) <= width => *line += &format!(" {word}"),
            _ => lines.push(word.into()),
        }
    }
    lines
}

/// A mark on the guide line, and text next to it.
fn row(mark: &str, style: Style, text: &str, extra: &str) -> String {
    format!(" {}  {}", ink(mark, style), body(text, extra))
}

/// Text that fits next to the guide line, and something less important behind or below it.
fn body(text: &str, extra: &str) -> String {
    // Indented lines are code or lists, their line breaks have to stay.
    let lines: Vec<String> = text.split('\n').flat_map(|l| if l.starts_with(' ') { vec![l.into()] } else { wrap(l, width()) }).collect();
    let used = lines.last().map_or(0, |l| columns(l));
    let extra = match extra {
        "" => String::new(),
        e if used + 2 + columns(e) <= width() => format!("  {}", ink(e, DIM)),
        e => format!("\n    {}", ink(wrap(e, width()).join("\n    "), DIM)),
    };
    rich(&lines.join("\n    ")) + &extra
}

#[derive(Clone, Copy, PartialEq)]
enum Last {
    Gap,
    Answer,
    Step,
    Commands,
    Other,
}

/// What foam printed so far, to draw the guide line in the right places and to take answers back.
struct Screen {
    /// The command and what it does, until the first output.
    header: Option<(String, String)>,
    last: Last,
    asked: bool,
    trail: Option<Trail>,
}

static SCREEN: Mutex<Screen> = Mutex::new(Screen { header: None, last: Last::Other, asked: false, trail: None });

fn screen() -> MutexGuard<'static, Screen> {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The answers inside `questions`.
struct Trail {
    answers: Vec<Answer>,
    /// The answer the next question gets without asking, while foam repeats the ones before the one to change.
    next: usize,
    /// What to start with in the question somebody went back to.
    redo: Option<Answer>,
    /// Terminal lines printed so far.
    lines: usize,
}

#[derive(Clone)]
struct Answer {
    input: String,
    choice: usize,
    picked: Vec<bool>,
    /// `Trail::lines` after this answer.
    end: usize,
}

impl Screen {
    fn repeating(&self) -> bool {
        self.trail.as_ref().is_some_and(|t| t.next < t.answers.len())
    }
}

/// Prints finished text and remembers how tall it is.
fn put(text: &str, last: Last) {
    let mut screen = screen();
    if screen.repeating() {
        return;
    }
    println!("{text}");
    screen.last = last;
    if let Some(trail) = &mut screen.trail {
        trail.lines += text.split('\n').map(|l| columns(&plain(l)).div_ceil(full_width()).max(1)).sum::<usize>();
    }
}

/// Draws a piece of the guide line between things that do not belong together.
fn gap_after(kinds: &[Last]) {
    let last = screen().last;
    if kinds.contains(&last) {
        put(&ink(" │", DIM), Last::Gap);
    }
}

/// Sets the line that says which command this is. It shows up with the first output, and only in a terminal.
pub fn header(command: &str, about: &str) {
    screen().header = Some((command.into(), about.into()));
}

fn open() {
    let Some((command, about)) = screen().header.take() else { return };
    let badge = ink(" F ", Style::new().white().bg(*ACCENT).bold());
    let text = body(&command, &about).replacen(&command, &ink(&command, Style::new().bold()), 1);
    println!("\n{badge} {text}");
    println!("{}", ink(" │", DIM));
    screen().last = Last::Gap;
}

/// The first title says what the command does, later ones start a section.
pub fn title(s: &str) {
    if !tty() {
        return println!("\n{}\n", ink(s, Style::new().fg(*ACCENT)));
    }
    if let Some((_, about)) = &mut screen().header {
        return *about = s.into();
    }
    put(&format!("\n    {}", ink(s, Style::new().bold())), Last::Other);
}

fn say(mark: &str, style: Style, s: &str) {
    if !tty() {
        return println!("{} {s}", ink(mark, style));
    }
    open();
    gap_after(&[Last::Commands]);
    put(&row(mark, style, s, ""), Last::Other);
}

pub fn ok(s: &str) {
    if tty() {
        gap_after(&[Last::Answer]);
    }
    say(symbol("✓", "√"), Style::new().green(), s);
}
pub fn info(s: &str) {
    say("·", DIM, s);
}
pub fn warn(s: &str) {
    if CI.get().is_some() {
        return println!("{}", annotation("warning", s));
    }
    say("!", Style::new().yellow().bold(), s);
}
pub fn error(e: &anyhow::Error) {
    if CI.get().is_some() {
        return println!("{}", annotation("error", &format!("{e:#}")));
    }
    if !tty() || !stderr().is_terminal() {
        let mark = if stderr().is_terminal() { ink("✗", Style::new().red()) } else { "✗".into() };
        return eprintln!("\n{mark} {e:#}");
    }
    let causes = e.chain().skip(1).map(|c| c.to_string()).collect::<Vec<_>>().join("\n    ");
    open();
    if screen().last != Last::Gap {
        eprintln!();
    }
    eprintln!("{}", row(symbol("✗", "x"), Style::new().red().bold(), &e.to_string(), ""));
    if !causes.is_empty() {
        eprintln!("    {}", ink(causes, DIM));
    }
}

/// Commands to copy, each with what it does. foam does not wrap them, because the line break would be copied too.
pub fn commands(heading: &str, rows: &[(&str, &str)]) {
    title(heading);
    let indent = if tty() { "    " } else { "  " };
    let longest = rows.iter().filter(|r| !r.1.is_empty()).map(|r| columns(r.0)).max().unwrap_or(0);
    let fits = !tty() || rows.iter().all(|r| longest + 4 + columns(r.1) <= width());
    // Whoever started foam with npx has no `foam` command.
    let npx = std::env::var_os("npm_command").is_some_and(|c| c == "exec");
    for (command, hint) in rows {
        let command = &if npx && command.starts_with("foam ") { format!("npx @oxums/{command}") } else { command.to_string() };
        let line = match *hint {
            "" => format!("{indent}{command}"),
            hint if fits => format!("{indent}{command:longest$}  {}", ink(format!("# {hint}"), DIM)),
            hint => wrap(hint, width() - 2).iter().map(|l| format!("{indent}{}\n", ink(format!("# {l}"), DIM))).collect::<String>() + indent + command,
        };
        put(&line, Last::Commands);
    }
}

/// Shows the command that gives the same result without questions, so that people learn the options. Nothing when foam asked none.
pub fn again(command: &str) {
    if screen().asked {
        commands("Next time without questions", &[(command, "")]);
    }
}

/// The known word somebody most likely meant. A wrong, missing, extra or swapped letter is one mistake, longer words may have two.
pub fn closest<'a>(typed: &str, known: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    // What many packages share says nothing: react-native-fs is no misspelled react-native-svg.
    let own = typed.rsplit('/').next().unwrap_or(typed).trim_start_matches("react-native-").trim_start_matches("expo-");
    let allowed = if own.len() < 6 { 1 } else { 2 };
    known.into_iter().map(|k| (strsim::osa_distance(typed, k), k)).filter(|(d, _)| *d <= allowed).min_by_key(|(d, _)| *d).map(|(_, k)| k)
}

/// The look of clap's help and errors.
pub fn styles() -> clap::builder::Styles {
    use clap::builder::styling::{Ansi256Color, AnsiColor, Color as Ansi, RgbColor, Style, Styles};
    let accent: Ansi = match *ACCENT {
        Color::Rgb(r, g, b) => RgbColor(r, g, b).into(),
        Color::Indexed(i) => Ansi256Color(i).into(),
        _ => AnsiColor::Magenta.into(),
    };
    Styles::styled().header(Style::new().bold()).usage(Style::new().bold()).literal(accent.on_default()).placeholder(Style::new().dimmed())
}

pub struct Item {
    pub label: String,
    pub hint: String,
}

impl Item {
    pub fn new(label: impl Into<String>, hint: impl Into<String>) -> Self {
        Self { label: label.into(), hint: hint.into() }
    }
}

/// Shows the default foam goes on with when it cannot ask, so that nobody has to guess what it chose.
fn unasked(question: &str, answer: &str) {
    info(&format!("{question} {answer}"));
}

/// Runs questions that belong together. When somebody goes back, `ask` runs again and gets the answers before that one by itself.
pub fn questions<T>(ask: impl Fn() -> Result<T>) -> Result<T> {
    if interactive() {
        open();
    }
    screen().trail = Some(Trail { answers: vec![], next: 0, redo: None, lines: 0 });
    let result = loop {
        match ask() {
            Err(e) if e.is::<Back>() => {}
            done => break done,
        }
        if let Some(trail) = &mut screen().trail {
            trail.next = 0;
        }
    };
    screen().trail = None;
    result
}

/// The error that takes `questions` back to the question before.
#[derive(Debug)]
struct Back;

impl std::fmt::Display for Back {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("back to the last question")
    }
}

/// Free text. `check` explains what is wrong with an answer.
pub fn text(question: &str, default: &str, check: fn(&str) -> Result<()>) -> Result<String> {
    if !interactive() {
        check(default).with_context(|| format!("no answer for \"{question}\", pass it as a flag"))?;
        unasked(question, default);
        return Ok(default.into());
    }
    let mut p = Prompt::new(question, &[], Kind::Text(check));
    p.hint = default.into();
    p.ask()?;
    Ok(p.answer())
}

pub fn confirm(question: &str, default: bool) -> Result<bool> {
    let items = [Item::new("Yes", ""), Item::new("No", "")];
    Ok(select(question, &items, usize::from(!default))? == 0)
}

/// One choice. Returns its index.
pub fn select(question: &str, items: &[Item], default: usize) -> Result<usize> {
    if !interactive() {
        unasked(question, &items[default].label);
        return Ok(default);
    }
    let mut p = Prompt::new(question, items, Kind::One);
    p.cursor = default;
    p.ask()?;
    Ok(p.visible()[p.cursor])
}

/// Any number of choices. Returns their indexes.
pub fn multiselect(question: &str, items: &[Item], defaults: &[usize]) -> Result<Vec<usize>> {
    if !interactive() {
        let names: Vec<&str> = defaults.iter().map(|&i| items[i].label.as_str()).collect();
        unasked(question, &if names.is_empty() { "none".into() } else { names.join(", ") });
        return Ok(defaults.to_vec());
    }
    let mut p = Prompt::new(question, items, Kind::Many);
    defaults.iter().for_each(|&i| p.picked[i] = true);
    p.ask()?;
    Ok((0..items.len()).filter(|&i| p.picked[i]).collect())
}

enum Kind {
    Text(fn(&str) -> Result<()>),
    One,
    Many,
}

#[derive(PartialEq, Debug)]
enum Flow {
    Stay,
    Done,
    Back,
    Cancel,
}

struct Prompt<'a> {
    question: &'a str,
    items: &'a [Item],
    kind: Kind,
    /// Typed text: the answer for `Text`, a filter for lists.
    input: String,
    /// Where typing goes, in characters.
    caret: usize,
    hint: String,
    cursor: usize,
    picked: Vec<bool>,
    problem: String,
    /// Whether the problem kept an answer from being accepted. Until then it is only help while typing.
    refused: bool,
    can_go_back: bool,
}

impl<'a> Prompt<'a> {
    fn new(question: &'a str, items: &'a [Item], kind: Kind) -> Self {
        Self {
            question,
            items,
            kind,
            input: String::new(),
            caret: 0,
            hint: String::new(),
            cursor: 0,
            picked: vec![false; items.len()],
            problem: String::new(),
            refused: false,
            can_go_back: false,
        }
    }

    /// The caret as a byte position in the input.
    fn at(&self) -> usize {
        self.input.char_indices().nth(self.caret).map_or(self.input.len(), |(i, _)| i)
    }

    fn visible(&self) -> Vec<usize> {
        let q = self.input.to_lowercase();
        (0..self.items.len()).filter(|&i| self.items[i].label.to_lowercase().contains(&q) || self.items[i].hint.to_lowercase().contains(&q)).collect()
    }

    fn answer(&self) -> String {
        match self.kind {
            Kind::Text(_) if self.input.is_empty() => self.hint.clone(),
            Kind::Text(_) => self.input.clone(),
            Kind::One => self.items[self.visible()[self.cursor]].label.clone(),
            Kind::Many => {
                let names: Vec<_> = self.items.iter().zip(&self.picked).filter(|(_, p)| **p).map(|(i, _)| i.label.as_str()).collect();
                if names.is_empty() { "none".into() } else { names.join(", ") }
            }
        }
    }

    fn key(&mut self, k: KeyEvent) -> Flow {
        let shown = self.visible();
        let before = self.input.clone();
        match k.code {
            KeyCode::Esc => return Flow::Cancel,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Flow::Cancel,
            KeyCode::BackTab if self.can_go_back => return Flow::Back,
            KeyCode::Enter => match self.kind {
                Kind::Text(check) => match check(&self.answer()) {
                    Ok(()) => return Flow::Done,
                    Err(e) => (self.problem, self.refused) = (e.to_string(), true),
                },
                Kind::One if shown.is_empty() => {}
                _ => return Flow::Done,
            },
            KeyCode::Up if !shown.is_empty() => self.cursor = (self.cursor + shown.len() - 1) % shown.len(),
            KeyCode::Down | KeyCode::Tab if !shown.is_empty() => self.cursor = (self.cursor + 1) % shown.len(),
            // Puts the default into the input, to change only a part of it.
            KeyCode::Tab if self.input.is_empty() => {
                self.input = self.hint.clone();
                self.caret = self.input.chars().count();
            }
            KeyCode::Char(' ') if matches!(self.kind, Kind::Many) => {
                if let Some(&i) = shown.get(self.cursor) {
                    self.picked[i] = !self.picked[i];
                }
            }
            // Windows reports AltGr, which types characters such as @ and \, as Ctrl and Alt.
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) || k.modifiers.contains(KeyModifiers::ALT) => {
                self.input.insert(self.at(), c);
                self.caret += 1;
            }
            KeyCode::Backspace if self.caret > 0 => {
                self.caret -= 1;
                self.input.remove(self.at());
            }
            KeyCode::Delete if self.at() < self.input.len() => _ = self.input.remove(self.at()),
            KeyCode::Left => self.caret = self.caret.saturating_sub(1),
            KeyCode::Right => self.caret = (self.caret + 1).min(self.input.chars().count()),
            KeyCode::Home => self.caret = 0,
            KeyCode::End => self.caret = self.input.chars().count(),
            _ => {}
        }
        if self.input != before {
            self.cursor = 0;
            self.refused = false;
            self.problem = match self.kind {
                Kind::Text(check) if !self.input.is_empty() => check(&self.input).err().map(|e| e.to_string()).unwrap_or_default(),
                _ => String::new(),
            };
        }
        Flow::Stay
    }

    /// The keys that work here, most important first, as many as fit.
    fn keys(&self, width: usize) -> String {
        let mut keys = match self.kind {
            Kind::Text(_) if self.input.is_empty() && !self.hint.is_empty() => vec!["enter accept", "tab edit"],
            Kind::Text(_) => vec!["enter accept"],
            Kind::One => vec!["↑↓ move", "enter accept"],
            Kind::Many => vec!["space pick", "enter accept"],
        };
        keys.extend(self.can_go_back.then_some("shift+tab back"));
        keys.extend((self.items.len() > ROWS).then_some("type to filter"));
        keys.push("esc cancel");
        let picked = self.picked.iter().filter(|p| **p).count();
        let mut line = if picked > 0 { format!("{picked} picked") } else { String::new() };
        for key in keys {
            let more = if line.is_empty() { key.into() } else { format!("{line} · {key}") };
            if columns(&more) <= width {
                line = more;
            }
        }
        line
    }

    /// The lines to draw in a terminal with this much room, and where its cursor goes.
    fn view(&self, width: usize, height: usize, gap: bool) -> (Vec<Line<'static>>, Option<Position>) {
        let accent = Style::new().fg(*ACCENT);
        let bar = || Span::styled(" │  ", accent);
        let mut lines: Vec<Line> = gap.then(|| Line::styled(" │", DIM)).into_iter().collect();
        for (i, part) in wrap(self.question, width).into_iter().enumerate() {
            let start = if i == 0 { Span::styled(format!(" {}  ", symbol("◆", "■")), accent) } else { bar() };
            lines.push(Line::from(vec![start, Span::from(part).bold()]));
        }

        let typed: String = self.input.chars().take(self.caret).collect();
        let (mut caret, mut typing) = (Position::default(), true);
        if let Kind::Text(_) = self.kind {
            // A long answer scrolls, so that the caret stays in sight.
            // shortcut: counts double-width characters as one here, use cells when somebody has such a long path
            let hidden = (columns(&typed) + 1).saturating_sub(width);
            let shown = if self.input.is_empty() { Span::styled(self.hint.clone(), DIM) } else { Span::raw(self.input.chars().skip(hidden).collect::<String>()) };
            caret = Position::new((4 + columns(&typed) - hidden) as u16, lines.len() as u16);
            lines.push(Line::from(vec![bar(), shown]));
        } else {
            caret.y = lines.len() as u16 - 1;
            let line = lines.last_mut().expect("the question");
            caret.x = (line.width() + 2 + columns(&typed)) as u16;
            if !self.input.is_empty() {
                line.push_span(Span::styled(format!("  {}", self.input), accent));
            }
            // In a short list nobody has to type, so it needs no cursor.
            typing = self.items.len() > ROWS || !self.input.is_empty();
        }

        let mut footer = if self.problem.is_empty() { vec![self.keys(width)] } else { wrap(&self.problem, width) };
        if !matches!(self.kind, Kind::Text(_)) {
            self.list(&mut lines, width, height.saturating_sub(footer.len()));
        }
        let style = if self.refused { Style::new().light_red() } else { DIM };
        lines.push(Line::from(vec![Span::styled(" └  ", accent), Span::styled(footer.remove(0), style)]));
        lines.extend(footer.into_iter().map(|l| Line::styled(format!("    {l}"), style)));
        (lines, typing.then_some(caret))
    }

    fn list(&self, lines: &mut Vec<Line>, width: usize, height: usize) {
        let accent = Style::new().fg(*ACCENT);
        let bar = || Span::styled(" │  ", accent);
        let shown = self.visible();
        if shown.is_empty() {
            return lines.push(Line::from(vec![bar(), Span::styled("nothing matches, backspace to go on", DIM)]));
        }
        let rows = height.saturating_sub(lines.len()).clamp(3, ROWS);
        // The current row stays in the middle, so that there is always something to see in both directions.
        let top = self.cursor.saturating_sub(rows / 2).min(shown.len().saturating_sub(rows));
        let end = shown.len().min(top + rows);
        let longest = self.items.iter().map(|i| columns(&i.label)).max().unwrap_or(0);
        for (row, &i) in shown.iter().enumerate().take(end).skip(top) {
            if row != self.cursor && ((row == top && top > 0) || (row + 1 == end && end < shown.len())) {
                let more = if row == top { format!("↑ {} more", top + 1) } else { format!("↓ {} more", shown.len() - row) };
                lines.push(Line::from(vec![bar(), Span::styled(format!("  {more}"), DIM)]));
                continue;
            }
            let (item, here, picked) = (&self.items[i], row == self.cursor, self.picked[i]);
            let mark = match self.kind {
                Kind::Many if picked => symbol("◼ ", "[x] "),
                Kind::Many => symbol("◻ ", "[ ] "),
                _ if here => symbol("● ", "> "),
                _ => symbol("○ ", "  "),
            };
            let mut line = Line::from(bar());
            if let Kind::Many = self.kind {
                line.push_span(Span::styled(if here { symbol("› ", "> ") } else { "  " }, accent));
            }
            line.push_span(Span::styled(mark, if here || picked { accent } else { DIM }));
            let label = format!("{}{}", item.label, " ".repeat(longest - columns(&item.label)));
            line.push_span(if here { Span::raw(label).bold() } else { Span::raw(label) });
            // Half a word helps nobody, so a hint that is cut to less than this stays out.
            let room = (width + 4).saturating_sub(line.width() + 2);
            if room >= 12 {
                let hint = if columns(&item.hint) <= room { item.hint.clone() } else { item.hint.chars().take(room - 1).chain(['…']).collect() };
                line.push_span(Span::styled(format!("  {hint}"), DIM));
            }
            lines.push(line);
        }
    }

    fn draw(&self, f: &mut Frame, gap: bool) {
        let (lines, caret) = self.view(usize::from(f.area().width).clamp(24, 110) - 4, f.area().height.into(), gap);
        if let Some(caret) = caret {
            f.set_cursor_position(Position::new(caret.x, f.area().y + caret.y));
        }
        f.render_widget(ratatui::text::Text::from(lines), f.area());
    }

    fn ask(&mut self) -> Result<()> {
        if let Some(trail) = &mut screen().trail {
            let known = trail.answers.get(trail.next).cloned();
            self.can_go_back = !trail.answers.is_empty();
            let repeating = known.is_some();
            if let Some(old) = known.or_else(|| trail.redo.take()) {
                self.caret = old.input.chars().count();
                (self.input, self.cursor, self.picked) = (old.input, old.choice, old.picked);
            }
            if repeating {
                trail.next += 1;
                return Ok(());
            }
        }
        open();
        gap_after(&[Last::Step, Last::Commands]);
        let gap = screen().last != Last::Gap;
        terminal::enable_raw_mode()?;
        let mut drawn: Option<(u16, Inline)> = None;
        let flow = loop {
            let rows = terminal::size().map_or(24, |(_, r)| if r == 0 { 24 } else { r });
            let needed = (self.view(width(), rows.into(), gap).0.len() as u16).min(rows);
            let (height, mut term) = match drawn.take() {
                Some((height, term)) if height >= needed => (height, term),
                old => {
                    if let Some((_, mut term)) = old {
                        wipe(&mut term)?;
                    }
                    (needed, inline(needed)?)
                }
            };
            term.draw(|f| self.draw(f, gap))?;
            drawn = Some((height, term));
            // Windows also reports key releases.
            if let Event::Key(k) = event::read()? && k.kind != KeyEventKind::Release {
                match self.key(k) {
                    Flow::Stay => {}
                    done => break done,
                }
            }
        };
        if let Some((_, mut term)) = drawn {
            wipe(&mut term)?;
        }
        restore();
        match flow {
            Flow::Cancel => {
                println!("{}", row(symbol("◇", "o"), DIM, "Cancelled", ""));
                std::process::exit(130);
            }
            Flow::Back => {
                let mut screen = screen();
                if let Some(trail) = &mut screen.trail {
                    trail.redo = trail.answers.pop();
                    let keep = trail.answers.last().map_or(0, |a| a.end);
                    // shortcut: wrong when the terminal was resized since, then a few old lines stay above the question
                    execute!(stdout(), cursor::MoveUp((trail.lines - keep) as u16), terminal::Clear(terminal::ClearType::FromCursorDown))?;
                    trail.lines = keep;
                    screen.last = if keep == 0 { Last::Gap } else { Last::Answer };
                }
                bail!(Back)
            }
            _ => {}
        }
        put(&row(symbol("◇", "o"), DIM, self.question, &self.answer()), Last::Answer);
        let (input, choice) = match self.kind {
            Kind::Text(_) => (self.input.clone(), 0),
            Kind::One => (String::new(), self.visible()[self.cursor]),
            Kind::Many => (String::new(), 0),
        };
        let mut screen = screen();
        screen.asked = true;
        if let Some(trail) = &mut screen.trail {
            trail.answers.push(Answer { input, choice, picked: self.picked.clone(), end: trail.lines });
            trail.next += 1;
        }
        Ok(())
    }
}

type Inline = Terminal<CrosstermBackend<std::io::Stdout>>;

/// Removes what was drawn and puts the cursor where it started. `Terminal::clear` leaves it at the end.
fn wipe(term: &mut Inline) -> Result<()> {
    let top = term.get_frame().area().y;
    Ok(execute!(stdout(), cursor::MoveTo(0, top), terminal::Clear(terminal::ClearType::FromCursorDown))?)
}

fn inline(height: u16) -> Result<Inline> {
    Ok(Terminal::with_options(CrosstermBackend::new(stdout()), TerminalOptions { viewport: Viewport::Inline(height) })?)
}

enum Msg {
    Log(String),
    Status(String),
}

/// Handed to the work inside `step`, to report progress and run programs.
pub struct Step {
    tx: Mutex<mpsc::Sender<Msg>>,
}

impl Step {
    fn send(&self, m: Msg) {
        let _ = self.tx.lock().unwrap().send(m);
    }

    /// A line of detail, shown briefly and kept in the log file.
    pub fn log(&self, line: impl Into<String>) {
        self.send(Msg::Log(line.into()));
    }

    /// Short text next to the step title.
    pub fn status(&self, s: impl Into<String>) {
        self.send(Msg::Status(s.into()));
    }

    /// Runs a program and streams its output into the step. Fails on a non-zero exit code.
    pub fn run(&self, c: &mut Command) -> Result<()> {
        self.run_each(c, |_| {})
    }

    /// Runs a PowerShell command as administrator, after Windows has asked the user. `$path` in the command is the given path.
    pub fn run_as_admin(&self, command: &str, path: &Path) -> Result<()> {
        // The path goes in escaped and encoded, so that no folder name can end the string and run as administrator.
        const SCRIPT: &str = r"
$ErrorActionPreference = 'Stop'
$path = [Management.Automation.Language.CodeGeneration]::EscapeSingleQuotedStringContent($env:FOAM_PATH)
$code = '$ErrorActionPreference = ''Stop''; $path = ''' + $path + '''; ' + $env:FOAM_COMMAND
$code = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
$p = Start-Process ($PSHOME + '\powershell.exe') -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $code
if ($p.ExitCode -ne 0) { throw 'Windows did not accept the change' }";
        self.status("confirm the prompt from Windows");
        self.run(proc::cmd("powershell")?.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]).env("FOAM_PATH", path).env("FOAM_COMMAND", command))
    }

    /// Like `run`, and also hands every line of output to `each`.
    pub fn run_each(&self, c: &mut Command, mut each: impl FnMut(&str)) -> Result<()> {
        let name = c.get_program().display().to_string();
        self.log(format!("$ {name} {}", c.get_args().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")));
        let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().with_context(|| format!("could not start {name}"))?;
        let (tx, rx) = mpsc::channel();
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as _)].into_iter().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(pipe);
                let mut buf = Vec::new();
                while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                    let line = plain(&String::from_utf8_lossy(&buf));
                    buf.clear();
                    if !line.is_empty() && tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for line in rx {
            each(&line);
            self.log(line);
        }
        let status = crate::proc::wait(&mut child)?;
        if !status.success() {
            bail!("{} failed ({status})", std::path::Path::new(&name).file_stem().unwrap_or_default().display());
        }
        Ok(())
    }
}

/// Removes colour codes and keeps only what a carriage return left on screen.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.trim_end().rsplit('\r').next().unwrap_or_default().chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(if c == '\t' { ' ' } else { c });
        } else if chars.next_if_eq(&'[').is_some() {
            while chars.next().is_some_and(|c| !c.is_ascii_alphabetic()) {}
        }
    }
    out
}

pub fn log_path() -> PathBuf {
    foam_home().join("last.log")
}

pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs_f32();
    if s < 60.0 { format!("{s:.1}s") } else { format!("{}m {:02}s", s as u32 / 60, s as u32 % 60) }
}

/// Runs one piece of work with a spinner, live output and a duration. Failures print the end of the log.
pub fn step<T: Send>(title: &str, work: impl FnOnce(&Step) -> Result<T> + Send) -> Result<T> {
    static LOG: OnceLock<Mutex<Option<File>>> = OnceLock::new();
    let log = LOG.get_or_init(|| {
        let _ = std::fs::create_dir_all(foam_home());
        Mutex::new(File::create(log_path()).ok())
    });
    let start = Instant::now();
    let (tx, rx) = mpsc::channel();
    let live = tty();
    if live {
        open();
        gap_after(&[Last::Answer, Last::Commands]);
    }
    let mut term = None;
    if CI.get().is_some() {
        println!("::group::{title}");
    } else if !live {
        println!("→ {title}");
    }
    let mut tail: VecDeque<String> = VecDeque::new();
    let mut status = String::new();
    let result = std::thread::scope(|scope| -> Result<Result<T>> {
        let job = scope.spawn(move || work(&Step { tx: Mutex::new(tx) }));
        loop {
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(m) => {
                    // Drain what is queued, so chatty programs do not cost a redraw per line.
                    for m in std::iter::once(m).chain(rx.try_iter()) {
                        match m {
                            Msg::Status(s) => status = s,
                            Msg::Log(l) => {
                                if let Some(f) = log.lock().unwrap().as_mut() {
                                    let _ = writeln!(f, "{l}");
                                }
                                if !live {
                                    println!("  {l}");
                                }
                                if tail.len() == 25 {
                                    tail.pop_front();
                                }
                                tail.push_back(l);
                            }
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            // Drawing something that is done a moment later only flickers.
            if live && term.is_none() && start.elapsed() > Duration::from_millis(150) {
                term = Some(inline(4)?);
            }
            if let Some(t) = &mut term {
                let frame = (start.elapsed().as_millis() / 80) as usize;
                let spin = symbol(SPINNER[frame % SPINNER.len()], ["|", "/", "-", "\\"][frame % 4]);
                t.draw(|f| {
                    let mut lines = vec![Line::from(vec![
                        Span::raw(format!(" {spin}  ")).fg(*ACCENT),
                        Span::raw(title).bold(),
                        Span::styled(format!("  {}  {status}", elapsed(start.elapsed())), DIM),
                    ])];
                    lines.extend(tail.iter().skip(tail.len().saturating_sub(3)).map(|l| Line::styled(format!(" │  {l}"), DIM)));
                    f.render_widget(ratatui::text::Text::from(lines), f.area());
                })?;
            }
        }
        Ok(job.join().unwrap_or_else(|_| bail!("foam crashed during \"{title}\"")))
    })?;
    if let Some(mut t) = term {
        wipe(&mut t)?;
        t.show_cursor()?;
    }
    let mut time = elapsed(start.elapsed());
    if !status.is_empty() && result.is_ok() {
        time = format!("{time}, {status}");
    }
    if let Some(steps) = CI.get() {
        println!("::endgroup::");
        steps.lock().unwrap().push((title.into(), time.clone()));
    }
    let (mark, style) = if result.is_ok() { (symbol("✓", "√"), Style::new().green()) } else { (symbol("✗", "x"), Style::new().red()) };
    if live {
        put(&row(mark, style, title, &time), Last::Step);
    } else {
        println!("{} {title}  {}", ink(mark, style), ink(time, DIM));
    }
    if result.is_err() {
        if live {
            tail.iter().for_each(|l| println!("    {}", ink(l, DIM)));
        }
        println!("{}{}", if live { "    " } else { "  " }, ink(format!("full log: {}", log_path().display()), DIM));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn press(p: &mut Prompt, code: KeyCode) -> Flow {
        p.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn screen(p: &Prompt) -> String {
        let mut t = Terminal::new(TestBackend::new(60, 8)).unwrap();
        t.draw(|f| p.draw(f, false)).unwrap();
        t.backend().to_string()
    }

    #[test]
    fn filters_and_picks() {
        let items = [Item::new("skia", "2D graphics"), Item::new("nativewind", "Tailwind"), Item::new("mmkv", "storage")];
        let mut p = Prompt::new("Libraries?", &items, Kind::Many);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Char(' '));
        "sto".chars().for_each(|c| _ = press(&mut p, KeyCode::Char(c)));
        assert!(screen(&p).contains("mmkv") && !screen(&p).contains("skia"));
        press(&mut p, KeyCode::Char(' '));
        assert_eq!(press(&mut p, KeyCode::Enter), Flow::Done);
        assert_eq!(p.answer(), "nativewind, mmkv");
    }

    #[test]
    fn select_with_no_match_does_not_finish() {
        let items = [Item::new("apk", "")];
        let mut p = Prompt::new("Output?", &items, Kind::One);
        press(&mut p, KeyCode::Char('z'));
        assert_eq!(press(&mut p, KeyCode::Enter), Flow::Stay);
        assert!(screen(&p).contains("nothing matches"));
    }

    #[test]
    fn bad_text_is_explained() {
        let mut p = Prompt::new("Name?", &[], Kind::Text(|s| if s == "ok" { Ok(()) } else { bail!("not ok") }));
        press(&mut p, KeyCode::Char('x'));
        assert_eq!(press(&mut p, KeyCode::Enter), Flow::Stay);
        assert!(screen(&p).contains("not ok"));
    }

    #[test]
    fn long_lists_scroll() {
        let items: Vec<Item> = (0..30).map(|i| Item::new(format!("item{i:02}"), "")).collect();
        let mut p = Prompt::new("Which?", &items, Kind::One);
        for i in 0..30 {
            let shown = screen(&p);
            let marked: Vec<&str> = shown.lines().filter(|l| l.contains('●')).collect();
            assert!(marked.len() == 1 && marked[0].contains(&format!("item{i:02}")), "{shown}");
            // Every item is either on screen or counted.
            let count = |arrow| shown.lines().find_map(|l| l.split_once(arrow)?.1.split(' ').nth(1)?.parse::<usize>().ok()).unwrap_or(0);
            assert_eq!(shown.matches("item").count() + count('↑') + count('↓'), 30, "{shown}");
            press(&mut p, KeyCode::Down);
        }
    }

    #[test]
    fn edits_the_default_in_the_middle() {
        let mut p = Prompt::new("Id?", &[], Kind::Text(|_| Ok(())));
        p.hint = "com.ü.app".into();
        for k in [KeyCode::Tab, KeyCode::Left, KeyCode::Left, KeyCode::Left, KeyCode::Left, KeyCode::Backspace, KeyCode::Char('x')] {
            press(&mut p, k);
        }
        assert_eq!(p.answer(), "com.x.app");
        p.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        p.key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT));
        assert_eq!(p.answer(), "com.x@.app");
    }

    #[test]
    fn wraps_between_words() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("C:/a/very/long/path is here", 8), ["C:/a/very/long/path", "is here"]);
    }

    #[test]
    fn annotations_are_one_line() {
        assert_eq!(annotation("error", "100% broken\r\nsecond line"), "::error::100%25 broken%0D%0Asecond line");
    }

    #[test]
    fn strips_escape_codes() {
        assert_eq!(plain("\u{1b}[32mdone\u{1b}[0m\tx\n"), "done x");
        assert_eq!(plain("10%\r20%\n"), "20%");
    }
}
