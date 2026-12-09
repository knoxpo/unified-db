//! Shared command-line surface for `unified-db` and `udb`: one static command table per
//! binary drives the help pages, the "did you mean" hint and the shell completion scripts,
//! so the three cannot drift apart. Styling only reaches help, version, completion and
//! error output; a command's own output is never touched.
use std::{fmt, io::IsTerminal};

type Rgb = (u8, u8, u8);

const CORAL: Rgb = (218, 119, 86);
const ORANGE: Rgb = (235, 150, 75);
const GOLD: Rgb = (245, 190, 90);
const CYAN: Rgb = (99, 200, 220);
const YELLOW: Rgb = (240, 200, 100);
const GREEN: Rgb = (120, 200, 120);
const RED: Rgb = (230, 90, 90);

/// Colours on or off. Off unless the stream is a terminal that takes them.
pub struct Style {
    on: bool,
}

impl Style {
    pub fn for_stdout() -> Self {
        Self::new(std::io::stdout().is_terminal())
    }
    pub fn for_stderr() -> Self {
        Self::new(std::io::stderr().is_terminal())
    }
    pub fn plain() -> Self {
        Style { on: false }
    }
    fn new(tty: bool) -> Self {
        let dumb = std::env::var_os("TERM").is_some_and(|term| term == "dumb");
        Style {
            on: tty && !dumb && std::env::var_os("NO_COLOR").is_none(),
        }
    }
    fn wrap(&self, code: &str, text: &str) -> String {
        if self.on {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
    fn rgb(&self, (r, g, b): Rgb, text: &str) -> String {
        self.wrap(&format!("38;2;{r};{g};{b}"), text)
    }
    fn bold(&self, text: &str) -> String {
        self.wrap("1", text)
    }
    fn dim(&self, text: &str) -> String {
        self.wrap("2", text)
    }
    fn header(&self, text: &str) -> String {
        self.wrap(&format!("1;38;2;{};{};{}", CORAL.0, CORAL.1, CORAL.2), text)
    }
    /// `error:` in bold red, for a binary's own error line.
    pub fn error_label(&self, label: &str) -> String {
        self.wrap(&format!("1;38;2;{};{};{}", RED.0, RED.1, RED.2), label)
    }
}

/// Wrong command line: unknown command, bad flag, missing value. Binaries exit 2 for it.
#[derive(Debug)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// One command or subcommand. `flags` rows are `("--out DIR", "what it does")`; a label
/// with a space takes a value.
pub struct Command {
    pub name: &'static str,
    pub args: &'static str,
    pub summary: &'static str,
    pub flags: &'static [(&'static str, &'static str)],
    pub examples: &'static [&'static str],
    pub notes: &'static [&'static str],
    pub subcommands: &'static [Command],
    /// Accepted, but left out of help and completions.
    pub hidden: bool,
}

impl Command {
    pub const fn new(name: &'static str, args: &'static str, summary: &'static str) -> Self {
        Command {
            name,
            args,
            summary,
            flags: &[],
            examples: &[],
            notes: &[],
            subcommands: &[],
            hidden: false,
        }
    }
    pub const fn flags(mut self, flags: &'static [(&'static str, &'static str)]) -> Self {
        self.flags = flags;
        self
    }
    pub const fn examples(mut self, examples: &'static [&'static str]) -> Self {
        self.examples = examples;
        self
    }
    pub const fn notes(mut self, notes: &'static [&'static str]) -> Self {
        self.notes = notes;
        self
    }
    pub const fn subcommands(mut self, subcommands: &'static [Command]) -> Self {
        self.subcommands = subcommands;
        self
    }
    pub const fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }
    /// Name and positional arguments, as the command lists show it: flags are on its own page.
    fn label(&self) -> String {
        std::iter::once(self.name)
            .chain(
                self.args
                    .split_whitespace()
                    .take_while(|word| !word.starts_with("--") && !word.starts_with("[--")),
            )
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The shells `completions` writes a script for.
pub const SHELLS: &[Command] = &[
    Command::new("bash", "", "Script for bash"),
    Command::new("zsh", "", "Script for zsh"),
    Command::new("fish", "", "Script for fish"),
];

/// A binary's whole command line.
pub struct App {
    pub bin: &'static str,
    /// Banner text; letters from `glyph`.
    pub logo: &'static str,
    pub name: &'static str,
    pub tagline: &'static str,
    pub version: &'static str,
    pub commands: &'static [Command],
    /// Flags accepted with any command.
    pub flags: &'static [(&'static str, &'static str)],
    pub examples: &'static [&'static str],
    pub exit_codes: &'static [(&'static str, &'static str)],
}

/// One letter of the banner, six rows of equal width.
fn glyph(letter: char) -> [&'static str; 6] {
    match letter {
        'U' => [
            "██╗   ██╗",
            "██║   ██║",
            "██║   ██║",
            "██║   ██║",
            "╚██████╔╝",
            " ╚═════╝ ",
        ],
        'N' => [
            "███╗   ██╗",
            "████╗  ██║",
            "██╔██╗ ██║",
            "██║╚██╗██║",
            "██║ ╚████║",
            "╚═╝  ╚═══╝",
        ],
        'I' => ["██╗", "██║", "██║", "██║", "██║", "╚═╝"],
        'F' => [
            "███████╗",
            "██╔════╝",
            "█████╗  ",
            "██╔══╝  ",
            "██║     ",
            "╚═╝     ",
        ],
        'E' => [
            "███████╗",
            "██╔════╝",
            "█████╗  ",
            "██╔══╝  ",
            "███████╗",
            "╚══════╝",
        ],
        'D' => [
            "██████╗ ",
            "██╔══██╗",
            "██║  ██║",
            "██║  ██║",
            "██████╔╝",
            "╚═════╝ ",
        ],
        'B' => [
            "██████╗ ",
            "██╔══██╗",
            "██████╔╝",
            "██╔══██╗",
            "██████╔╝",
            "╚═════╝ ",
        ],
        'O' => [
            " ██████╗ ",
            "██╔═══██╗",
            "██║   ██║",
            "██║   ██║",
            "╚██████╔╝",
            " ╚═════╝ ",
        ],
        'R' => [
            "██████╗ ",
            "██╔══██╗",
            "██████╔╝",
            "██╔══██╗",
            "██║  ██║",
            "╚═╝  ╚═╝",
        ],
        'M' => [
            "███╗   ███╗",
            "████╗ ████║",
            "██╔████╔██║",
            "██║╚██╔╝██║",
            "██║ ╚═╝ ██║",
            "╚═╝     ╚═╝",
        ],
        _ => ["  "; 6],
    }
}

/// The banner rows: six per line of `text`, so "UNIFIED DB\nORM" stacks two words.
fn logo(text: &str) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut block: [String; 6] = Default::default();
        for letter in line.chars() {
            for (row, part) in block.iter_mut().zip(glyph(letter)) {
                row.push_str(part);
            }
        }
        rows.extend(block);
    }
    rows
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

/// `  TITLE` then rows, the left column padded to its widest entry.
fn section(st: &Style, title: &str, rows: &[(&str, &str)], left: Rgb) -> String {
    let width = rows
        .iter()
        .map(|(l, _)| l.chars().count())
        .max()
        .unwrap_or(0)
        + 4;
    let mut out = format!("\n  {}\n", st.header(title));
    for (l, r) in rows {
        let pad = " ".repeat(width - l.chars().count());
        out.push_str(format!("    {}{pad}{r}", st.rgb(left, l)).trim_end());
        out.push('\n');
    }
    out
}

fn notes(st: &Style, lines: &[&str]) -> String {
    let mut out = String::new();
    if !lines.is_empty() {
        out.push('\n');
    }
    for line in lines {
        out.push_str(&format!("  {}\n", st.dim(line)));
    }
    out
}

/// Flag names in a row label: `-h, --help` gives both, `--out DIR` gives `--out` and true.
fn flag_names(label: &str) -> Vec<(&str, bool)> {
    label
        .split(", ")
        .filter_map(|part| {
            let mut words = part.split_whitespace();
            let name = words.next().filter(|n| n.starts_with('-') && *n != "--")?;
            Some((name, words.next().is_some()))
        })
        .collect()
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let cost = previous + usize::from(x != *y);
            previous = row[j + 1];
            row[j + 1] = cost.min(previous + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

fn unknown(kind: &str, word: &str, among: &[Command]) -> UsageError {
    let near = among
        .iter()
        .filter(|c| !c.hidden)
        .map(|c| (distance(word, c.name), c.name))
        .filter(|(d, _)| *d <= 2)
        .min();
    UsageError(match near {
        Some((_, name)) => format!("unknown {kind} '{word}' — did you mean '{name}'?"),
        None => format!("unknown {kind} '{word}'"),
    })
}

fn is_help(arg: &str) -> bool {
    matches!(arg, "-h" | "--help")
}

impl App {
    fn visible(&self) -> impl Iterator<Item = &Command> {
        self.commands.iter().filter(|c| !c.hidden)
    }

    /// The logo with a coral to gold gradient, then a box with name, version and directory.
    fn banner(&self, st: &Style) -> String {
        let rows = logo(self.logo);
        let version = format!("v{}", self.version);
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cwd = match std::env::var("HOME") {
            Ok(home) if !home.is_empty() && cwd.starts_with(&home) => {
                format!("~{}", &cwd[home.len()..])
            }
            _ => cwd,
        };
        // (plain text for the width, styled text to show)
        let lines = [
            (
                format!("{}  {version}", self.name),
                format!("{}  {}", st.bold(self.name), st.rgb(GREEN, &version)),
            ),
            (self.tagline.to_string(), st.dim(self.tagline)),
            (String::new(), String::new()),
            (format!("cwd: {cwd}"), st.dim(&format!("cwd: {cwd}"))),
        ];
        let width = lines
            .iter()
            .map(|(plain, _)| plain.chars().count() + 4)
            .chain(rows.iter().map(|row| row.chars().count()))
            .chain([50])
            .max()
            .unwrap_or(50);
        let mut out = String::from("\n");
        for (i, row) in rows.iter().enumerate() {
            // Each stacked word runs the whole gradient.
            let i = i % 6;
            let color = if i < 3 {
                lerp(CORAL, ORANGE, i as f32 / 2.0)
            } else {
                lerp(ORANGE, GOLD, (i - 3) as f32 / 2.0)
            };
            out.push_str(&format!("  {}\n", st.rgb(color, row.trim_end())));
        }
        out.push('\n');
        let bar = |l: &str, r: &str| st.rgb(CORAL, &format!("{l}{}{r}", "─".repeat(width)));
        let side = st.rgb(CORAL, "│");
        out.push_str(&format!("  {}\n", bar("╭", "╮")));
        for (plain, styled) in &lines {
            let pad = " ".repeat(width - plain.chars().count() - 2);
            out.push_str(&format!("  {side}  {styled}{pad}{side}\n"));
        }
        out.push_str(&format!("  {}\n", bar("╰", "╯")));
        out
    }

    /// The top-level help page.
    pub fn root_help(&self, st: &Style) -> String {
        let mut out = self.banner(st);
        let usage = format!("{} <command> [options]", self.bin);
        out.push_str(&section(st, "USAGE", &[(&usage, "")], CYAN));
        let labels: Vec<String> = self.visible().map(Command::label).collect();
        let rows: Vec<(&str, &str)> = labels
            .iter()
            .map(String::as_str)
            .zip(self.visible().map(|c| c.summary))
            .collect();
        out.push_str(&section(st, "COMMANDS", &rows, CYAN));
        out.push_str(&section(st, "OPTIONS", self.flags, YELLOW));
        out.push_str(&self.examples(st, self.examples));
        out.push_str(&section(st, "EXIT CODES", self.exit_codes, GREEN));
        out.push_str(&format!(
            "\n  {}\n\n",
            st.dim(&format!(
                "Run `{} help <command>` for a command's flags and examples.",
                self.bin
            ))
        ));
        out
    }

    fn examples(&self, st: &Style, examples: &[&str]) -> String {
        if examples.is_empty() {
            return String::new();
        }
        let rows: Vec<(&str, &str)> = examples.iter().map(|e| (*e, "")).collect();
        section(st, "EXAMPLES", &rows, CYAN)
    }

    fn find(&self, path: &[&str]) -> Option<&Command> {
        let (first, rest) = path.split_first()?;
        let mut command = self.commands.iter().find(|c| c.name == *first)?;
        for name in rest {
            command = command.subcommands.iter().find(|c| c.name == *name)?;
        }
        Some(command)
    }

    /// The help page of the command at `path`, such as `["schema", "push"]`.
    pub fn command_help(&self, st: &Style, path: &[&str]) -> Option<String> {
        let command = self.find(path)?;
        let full = format!("{} {}", self.bin, path.join(" "));
        let mut out = format!(
            "\n  {}  {}\n",
            st.header(&full),
            st.dim(command.summary.trim_end_matches('.'))
        );
        let subs: Vec<&Command> = command.subcommands.iter().filter(|c| !c.hidden).collect();
        let usage = match (command.args, subs.is_empty()) {
            ("", true) => full.clone(),
            ("", false) => format!("{full} <command>"),
            (args, _) => format!("{full} {args}"),
        };
        out.push_str(&section(st, "USAGE", &[(&usage, "")], CYAN));
        if !subs.is_empty() {
            let labels: Vec<String> = subs.iter().map(|c| c.label()).collect();
            let rows: Vec<(&str, &str)> = labels
                .iter()
                .map(String::as_str)
                .zip(subs.iter().map(|c| c.summary))
                .collect();
            out.push_str(&section(st, "COMMANDS", &rows, CYAN));
        }
        let mut flags = command.flags.to_vec();
        flags.push(("-h, --help", "Show this help"));
        out.push_str(&section(st, "FLAGS", &flags, YELLOW));
        out.push_str(&self.examples(st, command.examples));
        out.push_str(&notes(st, command.notes));
        out.push_str(&section(st, "EXIT CODES", self.exit_codes, GREEN));
        out.push('\n');
        Some(out)
    }

    /// Every flag in the table that takes a value, so its value is not read as a command.
    fn value_flags(&self) -> Vec<&'static str> {
        fn walk(commands: &'static [Command], out: &mut Vec<&'static str>) {
            for command in commands {
                out.extend(
                    command
                        .flags
                        .iter()
                        .flat_map(|(l, _)| flag_names(l))
                        .filter_map(|(n, v)| v.then_some(n)),
                );
                walk(command.subcommands, out);
            }
        }
        let mut out: Vec<&'static str> = self
            .flags
            .iter()
            .flat_map(|(l, _)| flag_names(l))
            .filter_map(|(n, v)| v.then_some(n))
            .collect();
        walk(self.commands, &mut out);
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Answers help, version and completion requests and refuses an unknown command.
    /// `Some(text)` goes to standard output and the binary is done; `None` means the
    /// command line is the binary's own to run.
    ///
    /// `--help` counts before the command and directly after the command or subcommand,
    /// never deeper: text a command takes, such as SQL, is not inspected.
    pub fn builtin(&self, st: &Style, args: &[String]) -> Result<Option<String>, UsageError> {
        let value_flags = self.value_flags();
        let mut args = args.iter().map(String::as_str);
        let first = loop {
            match args.next() {
                None => return Ok(None),
                Some(arg) if is_help(arg) => return Ok(Some(self.root_help(st))),
                Some("-V" | "--version") => {
                    return Ok(Some(format!("{} {}\n", self.bin, self.version)));
                }
                Some(arg) if value_flags.contains(&arg) => {
                    args.next();
                }
                Some(arg) if arg.starts_with('-') => {}
                Some(arg) => break arg,
            }
        };
        if first == "help" {
            let path: Vec<&str> = args.filter(|a| !a.starts_with('-')).collect();
            return match path.is_empty() {
                true => Ok(Some(self.root_help(st))),
                false => self
                    .command_help(st, &path)
                    .map(Some)
                    .ok_or_else(|| UsageError(format!("no help for '{}'", path.join(" ")))),
            };
        }
        let mut command = self
            .commands
            .iter()
            .find(|c| c.name == first)
            .ok_or_else(|| unknown("command", first, self.commands))?;
        let mut path = vec![first];
        loop {
            let next = args.next();
            if next.is_some_and(is_help) {
                return Ok(self.command_help(st, &path));
            }
            if command.subcommands.is_empty() {
                return Ok(None);
            }
            let Some(word) = next else {
                return Ok(self.command_help(st, &path));
            };
            command = command
                .subcommands
                .iter()
                .find(|c| c.name == word)
                .ok_or_else(|| {
                    unknown(
                        &format!("{} command", path.join(" ")),
                        word,
                        command.subcommands,
                    )
                })?;
            path.push(word);
            if path[0] == "completions" {
                return self.completions(word).map(Some);
            }
        }
    }

    /// A usage error as the binary prints it on standard error.
    pub fn usage_error(&self, st: &Style, message: &str) -> String {
        format!(
            "{} {message}\n  {}\n",
            st.error_label("error:"),
            st.dim(&format!("run `{} --help` for usage", self.bin))
        )
    }

    /// The completion script for `shell`: bash, zsh or fish.
    pub fn completions(&self, shell: &str) -> Result<String, UsageError> {
        match shell {
            "bash" => Ok(self.bash()),
            "zsh" => Ok(self.zsh()),
            "fish" => Ok(self.fish()),
            other => Err(UsageError(format!(
                "no completions for '{other}'; use bash, zsh or fish"
            ))),
        }
    }

    /// One per place in the command line a word can be completed.
    fn levels(&self) -> Vec<Level> {
        let flags = |rows: &'static [(&'static str, &'static str)]| {
            rows.iter()
                .flat_map(|(label, help)| {
                    flag_names(label)
                        .into_iter()
                        .map(move |(n, _)| (n.to_string(), *help))
                })
                .collect::<Vec<_>>()
        };
        let mut root: Vec<(String, &'static str)> = self
            .visible()
            .map(|c| (c.name.to_string(), c.summary))
            .collect();
        root.extend(flags(self.flags));
        let mut out = vec![(String::new(), root, false)];
        for command in self.visible() {
            let mut words: Vec<(String, &'static str)> = command
                .subcommands
                .iter()
                .filter(|c| !c.hidden)
                .map(|c| (c.name.to_string(), c.summary))
                .collect();
            words.extend(flags(command.flags));
            words.extend(flags(self.flags));
            if command.name == "help" {
                words.extend(self.visible().map(|c| (c.name.to_string(), c.summary)));
            }
            out.push((command.name.to_string(), words, takes_path(command.args)));
            for sub in command.subcommands.iter().filter(|c| !c.hidden) {
                let mut words = flags(sub.flags);
                words.extend(flags(self.flags));
                out.push((
                    format!("{} {}", command.name, sub.name),
                    words,
                    takes_path(sub.args),
                ));
            }
        }
        out
    }

    fn function(&self) -> String {
        format!("_{}", self.bin.replace('-', "_"))
    }

    fn bash(&self) -> String {
        let function = self.function();
        let mut arms = String::new();
        for (path, words, _) in self.levels() {
            let names: Vec<&str> = words.iter().map(|(n, _)| n.as_str()).collect();
            arms.push_str(&format!(
                "        \"{path}\") words=\"{}\" ;;\n",
                names.join(" ")
            ));
        }
        format!(
            r#"# bash completion for {bin}. Install: {bin} completions bash > ~/.local/share/bash-completion/completions/{bin}
{function}() {{
    local cur=${{COMP_WORDS[COMP_CWORD]}} cmd="" sub="" skip=0 i w words=""
    for ((i = 1; i < COMP_CWORD; i++)); do
        w=${{COMP_WORDS[i]}}
        if ((skip)); then skip=0; continue; fi
        case $w in
            {values}) skip=1 ;;
            -*) ;;
            *) if [[ -z $cmd ]]; then cmd=$w; elif [[ -z $sub ]]; then sub=$w; fi ;;
        esac
    done
    case "$cmd${{sub:+ $sub}}" in
{arms}        *) case "$cmd" in
{parents}            *) words="" ;;
        esac ;;
    esac
    COMPREPLY=($(compgen -W "$words" -- "$cur"))
}}
complete -o default -F {function} {bin}
"#,
            bin = self.bin,
            values = self.value_pattern(),
            parents = self.fallback_arms("            ", |names| format!("words=\"{names}\"")),
        )
    }

    /// `--home|--port`, or a pattern nothing matches when no flag takes a value.
    fn value_pattern(&self) -> String {
        match self.value_flags() {
            flags if flags.is_empty() => "--".to_string(),
            flags => flags.join("|"),
        }
    }

    /// Case arms for a command followed by a word that is no subcommand (a file, say):
    /// the command's own flags still complete.
    fn fallback_arms(&self, indent: &str, body: impl Fn(&str) -> String) -> String {
        let mut out = String::new();
        for (path, words, _) in self.levels() {
            if path.is_empty() || path.contains(' ') {
                continue;
            }
            let names: Vec<&str> = words
                .iter()
                .map(|(n, _)| n.as_str())
                .filter(|n| n.starts_with('-'))
                .collect();
            out.push_str(&format!("{indent}{path}) {} ;;\n", body(&names.join(" "))));
        }
        out
    }

    fn zsh(&self) -> String {
        let function = format!("_{}", self.bin);
        let quote = |text: &str| text.replace('\'', "'\\''");
        let items = |words: &[(String, &str)]| {
            words
                .iter()
                .map(|(name, help)| {
                    format!("'{}:{}'", quote(name), quote(&help.replace(':', "\\:")))
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut arms = String::new();
        let mut files = Vec::new();
        for (path, words, path_arg) in self.levels() {
            let pattern = match path.as_str() {
                "" => "''".to_string(),
                path => format!("'{path}'"),
            };
            arms.push_str(&format!("    {pattern}) items=({}) ;;\n", items(&words)));
            if path_arg {
                files.push(match path.contains(' ') {
                    true => format!("'{path}'"),
                    false => format!("'{path}'|'{path} '*"),
                });
            }
        }
        let files = match files.is_empty() {
            true => "'-'".to_string(),
            false => files.join("|"),
        };
        format!(
            r#"#compdef {bin}
# zsh completion for {bin}. Install: {bin} completions zsh > "${{fpath[1]}}/_{bin}"
{function}() {{
  local cmd="" sub="" w skip=0 key
  local -a items
  for w in ${{words[2,CURRENT-1]}}; do
    if (( skip )); then skip=0; continue; fi
    case $w in
      {values}) skip=1 ;;
      -*) ;;
      *) if [[ -z $cmd ]]; then cmd=$w; elif [[ -z $sub ]]; then sub=$w; fi ;;
    esac
  done
  key="$cmd${{sub:+ $sub}}"
  case $key in
{arms}    *) case $cmd in
{parents}      esac ;;
  esac
  (( $#items )) && _describe -t commands '{bin}' items
  case $key in
    {files}) _files ;;
  esac
}}
if [[ "${{funcstack[1]}}" == "{function}" ]]; then
  {function} "$@"
else
  compdef {function} {bin}
fi
"#,
            bin = self.bin,
            values = self.value_pattern(),
            parents = self.fallback_arms("        ", |names| format!("items=({names})")),
        )
    }

    fn fish(&self) -> String {
        let bin = self.bin;
        let quote = |text: &str| text.replace('\\', "\\\\").replace('\'', "\\'");
        let mut out = format!(
            "# fish completion for {bin}. Install: {bin} completions fish > ~/.config/fish/completions/{bin}.fish\n"
        );
        let flag = |condition: &str, label: &str, help: &str| {
            let mut line = format!("complete -c {bin}");
            if !condition.is_empty() {
                line.push_str(&format!(" -n '{condition}'"));
            }
            let mut value = false;
            for (name, takes) in flag_names(label) {
                value |= takes;
                match name.strip_prefix("--") {
                    Some(long) => line.push_str(&format!(" -l {long}")),
                    None => line.push_str(&format!(" -s {}", name.trim_start_matches('-'))),
                }
            }
            if value {
                line.push_str(" -r");
            }
            format!("{line} -d '{}'\n", quote(help))
        };
        for (label, help) in self.flags {
            out.push_str(&flag("", label, help));
        }
        for command in self.visible() {
            out.push_str(&format!(
                "complete -c {bin} -n __fish_use_subcommand -f -a {} -d '{}'\n",
                command.name,
                quote(command.summary)
            ));
            let seen = format!("__fish_seen_subcommand_from {}", command.name);
            for (label, help) in command.flags {
                out.push_str(&flag(&seen, label, help));
            }
            let subs: Vec<&Command> = command.subcommands.iter().filter(|c| !c.hidden).collect();
            let names: Vec<&str> = subs.iter().map(|c| c.name).collect();
            for sub in &subs {
                out.push_str(&format!(
                    "complete -c {bin} -n '{seen}; and not __fish_seen_subcommand_from {}' -f -a {} -d '{}'\n",
                    names.join(" "),
                    sub.name,
                    quote(sub.summary)
                ));
                let inner = format!("{seen}; and __fish_seen_subcommand_from {}", sub.name);
                for (label, help) in sub.flags {
                    out.push_str(&flag(&inner, label, help));
                }
            }
        }
        out
    }
}

/// Writes help or a script to standard output; a closed pipe (`| head`) is not an error.
pub fn emit(text: &str) {
    use std::io::Write;
    let _ = std::io::stdout().write_all(text.as_bytes());
}

/// (path such as "schema push", words to offer with their descriptions, takes a file).
type Level = (String, Vec<(String, &'static str)>, bool);

/// Whether a command's arguments name a file or directory to complete.
fn takes_path(args: &str) -> bool {
    args.contains("FILE") || args.contains("DIR")
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: App = App {
        bin: "unified-db",
        logo: "UNIFIED DB\nORM",
        name: "Unified DB",
        tagline: "test",
        version: "1.2.3",
        commands: &[
            Command::new("start", "", "Start it").flags(&[("--port PORT", "Port: it's new")]),
            Command::new("sql", "SQL [JSON]", "Run SQL"),
            Command::new("schema", "", "Schema files").subcommands(&[
                Command::new("push", "FILE [--prune]", "Push a file")
                    .flags(&[("--prune", "Drop what the file lacks")])
                    .examples(&["unified-db schema push app.udb"])
                    .notes(&["Runs in one transaction."]),
                Command::new("history", "", "List pushes"),
            ]),
            Command::new("completions", "bash|zsh|fish", "Print a completion script")
                .subcommands(SHELLS),
            Command::new("help", "[command]", "Show help"),
            Command::new("_serve", "", "Internal").hidden(),
        ],
        flags: &[("--home DIR", "Database home"), ("-h, --help", "Show help")],
        examples: &["unified-db start"],
        exit_codes: &[("0", "Done"), ("2", "Usage error")],
    };

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn builtin(line: &str) -> Result<Option<String>, UsageError> {
        APP.builtin(&Style::plain(), &args(line))
    }

    #[test]
    fn glyph_rows_share_a_width() {
        for letter in "UNIFEDBORM ".chars() {
            let rows = glyph(letter);
            assert!(
                rows.iter()
                    .all(|r| r.chars().count() == rows[0].chars().count()),
                "{letter}"
            );
        }
    }

    #[test]
    fn banner_box_is_rectangular_and_as_wide_as_the_logo() {
        let banner = APP.banner(&Style::plain());
        let boxed: Vec<&str> = banner
            .lines()
            .filter(|l| l.trim_start().starts_with(['╭', '│', '╰']))
            .collect();
        assert_eq!(boxed.len(), 6);
        // Two stacked words: twelve logo rows above the box.
        assert_eq!(
            banner
                .lines()
                .filter(|l| l.contains('█') || l.contains('╚'))
                .count(),
            12
        );
        let width = boxed[0].chars().count();
        assert!(boxed.iter().all(|l| l.chars().count() == width));
        assert!(width >= logo(APP.logo)[0].chars().count());
    }

    #[test]
    fn plain_pages_carry_no_escapes_and_coloured_ones_do() {
        let plain = Style::plain();
        let pages = [
            APP.root_help(&plain),
            APP.command_help(&plain, &["schema", "push"]).unwrap(),
            APP.usage_error(&plain, "bad"),
        ];
        assert!(pages.iter().all(|p| !p.contains('\x1b')));
        assert!(
            APP.root_help(&Style { on: true })
                .contains("\x1b[1;38;2;218;119;86mUSAGE")
        );
    }

    #[test]
    fn root_help_lists_visible_commands_only() {
        let help = APP.root_help(&Style::plain());
        for name in ["start", "sql SQL [JSON]", "schema", "completions", "help"] {
            assert!(help.contains(&format!("    {name}")), "{name}");
        }
        assert!(!help.contains("_serve"));
        assert!(help.contains("    schema ") && !help.contains("[--prune]"));
        assert!(help.contains("--home DIR") && help.contains("EXIT CODES"));
    }

    #[test]
    fn every_command_path_has_a_help_page() {
        let plain = Style::plain();
        for command in APP.commands {
            assert!(APP.command_help(&plain, &[command.name]).is_some());
            for sub in command.subcommands {
                assert!(
                    APP.command_help(&plain, &[command.name, sub.name])
                        .is_some()
                );
            }
        }
        let push = APP.command_help(&plain, &["schema", "push"]).unwrap();
        assert!(push.contains("unified-db schema push FILE [--prune]"));
        assert!(push.contains("--prune") && push.contains("Runs in one transaction."));
        assert!(APP.command_help(&plain, &["schema", "nope"]).is_none());
    }

    #[test]
    fn builtin_answers_help_and_version_and_leaves_commands_alone() {
        assert!(builtin("--help").unwrap().unwrap().contains("COMMANDS"));
        assert!(builtin("help").unwrap().unwrap().contains("COMMANDS"));
        assert_eq!(builtin("--version").unwrap().unwrap(), "unified-db 1.2.3\n");
        assert!(
            builtin("help schema push")
                .unwrap()
                .unwrap()
                .contains("--prune")
        );
        assert!(
            builtin("schema push --help")
                .unwrap()
                .unwrap()
                .contains("--prune")
        );
        assert!(builtin("schema").unwrap().unwrap().contains("history"));
        assert!(
            builtin("--home /x start -h")
                .unwrap()
                .unwrap()
                .contains("--port PORT")
        );
        // A command's own arguments are the command's.
        assert!(builtin("").unwrap().is_none());
        assert!(builtin("--home help").unwrap().is_none());
        assert!(builtin("start").unwrap().is_none());
        assert!(builtin("_serve").unwrap().is_none());
        assert!(builtin("schema push app.udb").unwrap().is_none());
        assert!(builtin("sql SELECT --help").unwrap().is_none());
        assert!(
            builtin("sql --help")
                .unwrap()
                .unwrap()
                .contains("unified-db sql SQL")
        );
    }

    #[test]
    fn unknown_words_are_usage_errors_with_a_near_match() {
        let error = |line: &str| builtin(line).unwrap_err().0;
        assert_eq!(
            error("statr"),
            "unknown command 'statr' — did you mean 'start'?"
        );
        assert_eq!(error("zzzzzz"), "unknown command 'zzzzzz'");
        assert!(error("schema psuh").contains("did you mean 'push'?"));
        assert!(error("_serv").starts_with("unknown command '_serv'"));
        assert!(!error("_serv").contains("_serve"));
        assert_eq!(error("help nope"), "no help for 'nope'");
        assert!(error("completions tcsh").contains("unknown completions command"));
    }

    #[test]
    fn completion_scripts_name_every_visible_command_and_flag() {
        for shell in ["bash", "zsh", "fish"] {
            let script = builtin(&format!("completions {shell}")).unwrap().unwrap();
            for word in ["start", "sql", "schema", "push", "history", "completions"] {
                assert!(script.contains(word), "{shell}: {word}");
            }
            for flag in ["home", "port", "prune"] {
                assert!(script.contains(flag), "{shell}: {flag}");
            }
            assert!(!script.contains("_serve"), "{shell}");
        }
        assert!(APP.completions("tcsh").is_err());
        // A flag that takes a value hides that value from the command search.
        assert!(APP.bash().contains("--home|--port) skip=1"));
        assert!(APP.fish().contains("-l home -r"));
        assert!(APP.zsh().contains("'start:Start it'"));
        assert!(APP.zsh().contains("Port\\: it'\\''s new"));
    }
}
