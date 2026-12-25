//! Reads the command line: `-name value`, `-name=value` or `--name value`.

use std::process;

enum Kind<'a> {
    Text(&'a mut String),
    Switch(&'a mut bool),
}

/// The parameters a program accepts.
#[derive(Default)]
pub struct Flags<'a>(Vec<(&'static str, &'static str, Kind<'a>)>);

impl<'a> Flags<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a parameter with a value; `into` holds the default one.
    pub fn text(mut self, name: &'static str, into: &'a mut String, help: &'static str) -> Self {
        self.0.push((name, help, Kind::Text(into)));
        self
    }

    /// Adds a parameter without a value.
    pub fn switch(mut self, name: &'static str, into: &'a mut bool, help: &'static str) -> Self {
        self.0.push((name, help, Kind::Switch(into)));
        self
    }

    /// Fills in the parameters from the program's command line. If it's wrong or asks for
    /// help, it explains how to use it and ends the program.
    pub fn parse(self) {
        let help = self.help();
        match self.read(std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned())) {
            Ok(true) => {}
            Ok(false) => {
                println!("{help}");
                process::exit(0);
            }
            Err(e) => {
                eprintln!("{e}\n{help}");
                process::exit(2);
            }
        }
    }

    fn help(&self) -> String {
        let line = |(name, help, kind): &(&str, &str, Kind)| match kind {
            Kind::Text(v) if v.is_empty() => format!("  -{name} <value>\n        {help}"),
            Kind::Text(v) => format!("  -{name} <value>\n        {help} (default: {v})"),
            Kind::Switch(_) => format!("  -{name}\n        {help}"),
        };
        self.0.iter().map(line).collect::<Vec<_>>().join("\n")
    }

    /// `false` means it asked for help.
    fn read(mut self, args: impl IntoIterator<Item = String>) -> Result<bool, String> {
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let flag = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')).ok_or_else(|| format!("unexpected parameter: {arg}"))?;
            let (name, value) = flag.split_once('=').map_or((flag, None), |(n, v)| (n, Some(v.to_owned())));
            if matches!(name, "h" | "help") {
                return Ok(false);
            }
            let (_, _, kind) = self.0.iter_mut().find(|f| f.0 == name).ok_or_else(|| format!("unknown parameter: {arg}"))?;
            match kind {
                Kind::Text(into) => **into = value.or_else(|| args.next()).ok_or_else(|| format!("-{name} needs a value"))?,
                Kind::Switch(into) => {
                    **into = match value.as_deref() {
                        None | Some("true") => true,
                        Some("false") => false,
                        Some(v) => return Err(format!("-{name} is true or false, not {v}")),
                    }
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(args: &[&str]) -> (Result<bool, String>, String, bool) {
        let (mut home, mut quiet) = ("default".to_owned(), false);
        let r = Flags::new().text("home", &mut home, "folder").switch("quiet", &mut quiet, "no icon").read(args.iter().map(|s| (*s).to_owned()));
        (r, home, quiet)
    }

    #[test]
    fn parameters() {
        assert_eq!(read(&[]), (Ok(true), "default".into(), false));
        assert_eq!(read(&["-home", "C:/a b", "-quiet"]), (Ok(true), "C:/a b".into(), true));
        assert_eq!(read(&["--home=-x=1", "--quiet=false"]), (Ok(true), "-x=1".into(), false));
        assert_eq!(read(&["-help"]).0, Ok(false));
        for bad in [&["home"][..], &["-nothing"], &["-home"], &["-quiet=yes"]] {
            assert!(read(bad).0.is_err(), "{bad:?}");
        }
    }
}
