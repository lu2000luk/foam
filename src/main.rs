mod android;
mod cmd;
mod npm;
mod proc;
mod project;
mod ui;

use anyhow::Result;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand};

/// Fast, predictable Expo projects for Android and web
#[derive(Parser)]
#[command(name = "foam", bin_name = "foam", version, propagate_version = true, styles = ui::styles())]
struct Cli {
    /// Never prompt: take flags and defaults
    #[arg(short = 'y', long, global = true)]
    yes: bool,
    /// Package manager to use [default: the project's own, else the first installed of this list]
    #[arg(long, global = true, value_enum)]
    pm: Option<project::Pm>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a project (Android and web, dev build, oxc tooling)
    #[command(visible_alias = "init")]
    New(cmd::new::Args),
    /// Add libraries and set them up completely
    #[command(visible_aliases = ["install", "i"])]
    Add(cmd::add::Args),
    /// Run the app on a device, emulator or the web
    Dev(cmd::dev::Args),
    /// Build an APK or AAB with layered caching
    Build(cmd::build::Args),
    /// Generate a GitHub Actions workflow
    Ci(cmd::ci::Args),
    /// Find and fix setup problems
    Doctor(cmd::doctor::Args),
    /// Update the Expo SDK, the libraries and the tooling
    Upgrade(cmd::upgrade::Args),
}

/// Words people know from other tools.
const OTHER_NAMES: &[(&str, &str)] = &[
    ("create", "new"),
    ("run", "dev"),
    ("start", "dev"),
    ("apk", "build"),
    ("aab", "build"),
    ("update", "upgrade"),
    ("check", "doctor"),
];

fn main() {
    let matches = Cli::command().try_get_matches().unwrap_or_else(|e| suggest(e, std::env::args().skip(1)).exit());
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    ui::init(cli.yes);
    if let Some(pm) = cli.pm {
        let _ = project::CHOSEN.set(pm);
    }
    if let Err(e) = run(&matches) {
        ui::error(&e);
        std::process::exit(1);
    }
}

/// clap only suggests words that share most letters in the same place. This adds swapped letters in short words,
/// names from other tools, and options that are plain words for foam.
fn suggest(mut e: clap::Error, args: impl IntoIterator<Item = String>) -> clap::Error {
    let one = |kind| match e.get(kind) {
        Some(ContextValue::String(s)) => s.clone(),
        _ => String::new(),
    };
    let foam = Cli::command();
    match e.kind() {
        ErrorKind::InvalidSubcommand => {
            let typed = one(ContextKind::InvalidSubcommand);
            let other = OTHER_NAMES.iter().find(|(name, _)| *name == typed).map(|(_, command)| *command);
            // One letter is close to every short word.
            let names = foam.get_subcommands().flat_map(|c| [c.get_name()].into_iter().chain(c.get_visible_aliases())).filter(|n| n.len() > 1);
            if let Some(command) = other.or_else(|| ui::closest(&typed, names)) {
                e.insert(ContextKind::SuggestedSubcommand, ContextValue::Strings(vec![command.into()]));
            }
        }
        ErrorKind::UnknownArgument => {
            let typed = one(ContextKind::InvalidArg);
            let command = args.into_iter().find_map(|a| foam.find_subcommand(a)).unwrap_or(&foam);
            let options: Vec<&str> = command.get_arguments().chain(foam.get_arguments()).filter_map(|a| a.get_long()).chain(["help", "version"]).collect();
            let words: Vec<_> = command.get_positionals().flat_map(|a| a.get_possible_values()).collect();
            let typed = typed.trim_start_matches('-');
            if let Some(option) = ui::closest(typed, options) {
                e.insert(ContextKind::SuggestedArg, ContextValue::String(format!("--{option}")));
                // Says how to pass the misspelled option as a value.
                e.remove(ContextKind::Suggested);
            } else if let Some(word) = ui::closest(typed, words.iter().map(|w| w.get_name())) {
                let tip = format!("it goes without dashes: 'foam {} {word}'", command.get_name());
                e.insert(ContextKind::Suggested, ContextValue::StyledStrs(vec![tip.into()]));
            }
        }
        ErrorKind::InvalidValue => {
            if let Some(ContextValue::Strings(valid)) = e.get(ContextKind::ValidValue)
                && let Some(value) = ui::closest(&one(ContextKind::InvalidValue), valid.iter().map(String::as_str)).map(String::from)
            {
                e.insert(ContextKind::SuggestedValue, ContextValue::String(value));
            }
        }
        _ => {}
    }
    e
}

fn run(matches: &ArgMatches) -> Result<()> {
    if let Some(c) = matches.subcommand_name().and_then(|name| Cli::command().find_subcommand(name).cloned()) {
        ui::header(&format!("foam {}", c.get_name()), &about(&c));
    }
    match Cli::from_arg_matches(matches)?.cmd {
        Some(Cmd::New(a)) => cmd::new::run(a),
        Some(Cmd::Add(a)) => cmd::add::run(a),
        Some(Cmd::Dev(a)) => cmd::dev::run(a),
        Some(Cmd::Build(a)) => cmd::build::run(a),
        Some(Cmd::Ci(a)) => cmd::ci::run(a),
        Some(Cmd::Doctor(a)) => cmd::doctor::run(a),
        Some(Cmd::Upgrade(a)) => cmd::upgrade::run(a),
        None => home(),
    }
}

fn about(command: &clap::Command) -> String {
    command.get_about().map(|a| a.to_string()).unwrap_or_default()
}

/// Bare `foam`: a menu in a terminal, the help text anywhere else.
fn home() -> Result<()> {
    let mut foam = Cli::command();
    if !ui::interactive() {
        return Ok(foam.print_help()?);
    }
    ui::header(concat!("foam ", env!("CARGO_PKG_VERSION")), &about(&foam));
    let project = project::Project::find();
    match &project {
        Ok(p) => {
            let name = p.root.file_name().unwrap_or_default().to_string_lossy();
            let sdk = p.sdk().map(|v| format!("Expo SDK {v}, ")).unwrap_or_default();
            ui::info(&format!("{name}: {sdk}{}", p.pm.name()));
        }
        Err(e) => ui::info(&e.to_string()),
    }
    // Everything except `new` needs a project.
    let mut items: Vec<ui::Item> = foam
        .get_subcommands()
        .filter(|c| (c.get_name() == "new") != project.is_ok())
        .map(|c| ui::Item::new(c.get_name(), about(c)))
        .collect();
    items.sort_by_key(|i| i.label != "dev");
    let help = items.len();
    items.push(ui::Item::new("help", "List every command"));
    let pick = ui::select("What do you want to do?", &items, 0)?;
    if pick == help {
        println!();
        return Ok(foam.print_help()?);
    }
    run(&foam.get_matches_from(["foam", items[pick].label.as_str()]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_right_word() {
        let tip = |line: &str| {
            let args = || line.split(' ').map(String::from);
            let text = suggest(Cli::try_parse_from(args()).err().unwrap(), args().skip(1)).to_string();
            text.split_once("tip: ").map(|t| t.1.lines().next().unwrap().to_string()).unwrap_or_default()
        };
        for (line, right) in [
            ("foam buidl", "'build'"),
            ("foam ic", "exists: 'ci'"),
            ("foam create shop", "'new'"),
            ("foam instal skia", "exists: 'install'"),
            ("foam install --yse skia", "'--yes'"),
            ("foam new --yse", "'--yes'"),
            ("foam new --pakcage a.b", "'--package'"),
            ("foam build akp", "'apk'"),
            ("foam build --relase", "'foam build release'"),
            ("foam ci --to artefacts", "'artifacts'"),
            ("foam --pm bnu", "'bun'"),
        ] {
            assert!(tip(line).contains(right), "{line}: {}", tip(line));
        }
        assert_eq!(tip("foam xyzzy"), "");
    }

    #[test]
    fn names_from_other_tools() {
        let command = |name| Cli::try_parse_from(["foam", name, "x"]).ok().unwrap().cmd;
        assert!(matches!(command("install"), Some(Cmd::Add(_))) && matches!(command("i"), Some(Cmd::Add(_))));
        assert!(matches!(command("init"), Some(Cmd::New(_))));
    }

    /// Agents only know what SKILL.md tells them.
    #[test]
    fn skill_covers_everything() {
        let skill = include_str!("../skills/foam/SKILL.md");
        let section = |name: &str| skill.split("\n## ").find(|s| s.starts_with(name)).unwrap_or_else(|| panic!("SKILL.md has no section about {name}"));
        for command in Cli::command().get_subcommands() {
            let text = section(&format!("foam {}", command.get_name()));
            for option in command.get_arguments().filter_map(|a| a.get_long()) {
                assert!(text.contains(&format!("`--{option}")), "SKILL.md does not explain `foam {} --{option}`", command.get_name());
            }
        }
        for option in Cli::command().get_arguments().filter_map(|a| a.get_long()) {
            assert!(section("Options every command takes").contains(&format!("`--{option}")), "SKILL.md does not explain --{option}");
        }
        for library in cmd::add::choices() {
            assert!(section("foam add").contains(&format!("| `{}` |", library.label)), "SKILL.md does not list {}", library.label);
        }
    }
}
