// Modified for Distill by Samuel Fajreldines, 2026.
//! A strict flag parser in the shape of Node's `parseArgs`: `--name value`,
//! `--name=value` and boolean `--name`; an unknown flag is an error.

use std::collections::{BTreeMap, BTreeSet};

use crate::Fail;

/// One accepted option: its name without the dashes, and whether it takes a value.
pub type Opt = (&'static str, bool);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub positionals: Vec<String>,
    values: BTreeMap<String, Vec<String>>,
    flags: BTreeSet<String>,
}

impl Parsed {
    /// The last value given for `name`.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|values| values.last())
            .map(String::as_str)
    }

    /// Every value given for `name`, in order.
    pub fn values(&self, name: &str) -> &[String] {
        self.values.get(name).map_or(&[], Vec::as_slice)
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

/// Parses `args` against `options`. With `allow_positionals` false a bare word is an error.
pub fn parse(args: &[String], options: &[Opt], allow_positionals: bool) -> Result<Parsed, Fail> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        index += 1;
        if arg == "--" {
            parsed.positionals.extend(args.iter().skip(index).cloned());
            break;
        }
        let Some(body) = arg.strip_prefix("--") else {
            // As `parseArgs` does, every word that starts with a dash is an
            // option, even `-3`; only a lone `-` is a positional.
            if arg.len() > 1 && arg.starts_with('-') {
                return Err(Fail::new(format!("Unknown option '{arg}'")));
            }
            if !allow_positionals {
                return Err(Fail::new(format!("Unexpected argument '{arg}'")));
            }
            parsed.positionals.push(arg.clone());
            continue;
        };
        let (name, inline) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (body, None),
        };
        let Some((_, takes_value)) = options.iter().find(|(option, _)| *option == name) else {
            return Err(Fail::new(format!("Unknown option '--{name}'")));
        };
        if *takes_value {
            let value = match inline {
                Some(value) => value,
                None => {
                    let next = args.get(index).ok_or_else(|| {
                        Fail::new(format!("Option '--{name} <value>' argument missing"))
                    })?;
                    // A value that starts with a dash is ambiguous, as in
                    // `parseArgs`; `--name=-x` says it on purpose.
                    if next.len() > 1 && next.starts_with('-') {
                        return Err(Fail::new(format!(
                            "Option '--{name}' argument is ambiguous.\n\
                             Did you forget to specify the option argument for '--{name}'?\n\
                             To specify an option argument starting with a dash use '--{name}=-XYZ'."
                        )));
                    }
                    index += 1;
                    next.clone()
                }
            };
            parsed
                .values
                .entry(name.to_owned())
                .or_default()
                .push(value);
        } else {
            if inline.is_some() {
                return Err(Fail::new(format!(
                    "Option '--{name}' does not take an argument"
                )));
            }
            parsed.flags.insert(name.to_owned());
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn values_flags_and_positionals() {
        let parsed = parse(
            &strings(&["a", "--label", "x", "--json", "--n=3", "b", "--", "--c"]),
            &[("label", true), ("json", false), ("n", true)],
            true,
        )
        .expect("parses");
        assert_eq!(parsed.positionals, strings(&["a", "b", "--c"]));
        assert_eq!(parsed.value("label"), Some("x"));
        assert_eq!(parsed.value("n"), Some("3"));
        assert!(parsed.flag("json"));
    }

    #[test]
    fn unknown_and_missing_values_fail() {
        assert!(parse(&strings(&["--nope"]), &[], true).is_err());
        assert!(parse(&strings(&["--label"]), &[("label", true)], true).is_err());
        assert!(parse(&strings(&["word"]), &[], false).is_err());
        // `parseArgs` reads `-3` as an option; a positional starts with `--`.
        assert!(parse(&strings(&["-3"]), &[], true).is_err());
        assert_eq!(
            parse(&strings(&["--", "-3"]), &[], true)
                .expect("positional")
                .positionals,
            strings(&["-3"])
        );
    }

    #[test]
    fn a_value_that_starts_with_a_dash_is_ambiguous_as_in_node() {
        // `node -e 'require("node:util").parseArgs({args:["--label","-x"],...})'`
        let error = parse(&strings(&["--label", "-x"]), &[("label", true)], true).unwrap_err();
        assert_eq!(
            error.message,
            "Option '--label' argument is ambiguous.\n\
             Did you forget to specify the option argument for '--label'?\n\
             To specify an option argument starting with a dash use '--label=-XYZ'."
        );
        assert!(parse(&strings(&["--count", "-3"]), &[("count", true)], true).is_err());
        // A value after `=` keeps its leading dash, and a lone `-` is a value.
        let parsed = parse(&strings(&["--count=-3"]), &[("count", true)], true).expect("inline");
        assert_eq!(parsed.value("count"), Some("-3"));
        let parsed = parse(&strings(&["--count", "-"]), &[("count", true)], true).expect("dash");
        assert_eq!(parsed.value("count"), Some("-"));
    }
}
