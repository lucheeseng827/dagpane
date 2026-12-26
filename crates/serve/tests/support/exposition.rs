//! A strict reader of a page of metrics, in the text format Prometheus scrapes.
//!
//! Stricter than Prometheus, which takes what it can: a page with a family split in two, or a
//! histogram whose buckets do not add up, is scraped without a word and charted wrong. Every page
//! a test takes goes through [`Exposition::parse`], so every one of them is held to all of it.

// Shared by the tests of `src/metrics.rs`, which are compiled into the crate, and by
// `tests/metrics.rs`, and neither uses all of it.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

/// A sample's labels, by name.
pub type Labels = BTreeMap<String, String>;

/// A page, read.
#[derive(Debug)]
pub struct Exposition {
    /// Each family's type, by its name.
    pub families: BTreeMap<String, String>,
    /// Every sample, by its name and its labels.
    samples: BTreeMap<(String, Labels), f64>,
}

impl Exposition {
    /// Read `page`, and panic at the first thing wrong with it, saying what and on which line.
    pub fn parse(page: &str) -> Exposition {
        assert!(page.ends_with('\n'), "the last line does not end");
        let mut families: BTreeMap<String, String> = BTreeMap::new();
        let mut samples = BTreeMap::new();
        // The family being read, its type, and how many samples it has had.
        let mut family: Option<(String, String, usize)> = None;
        let mut lines = page.lines().peekable();
        while let Some(line) = lines.next() {
            if let Some(rest) = line.strip_prefix("# HELP ") {
                ended(&family);
                let (name, help) = rest.split_once(' ').expect(line);
                assert!(!help.trim().is_empty(), "{name} says nothing of itself");
                let kind = lines
                    .next()
                    .and_then(|l| l.strip_prefix("# TYPE "))
                    .and_then(|l| l.strip_prefix(name))
                    .and_then(|l| l.strip_prefix(' '))
                    .unwrap_or_else(|| panic!("no TYPE under the HELP of {name}"));
                assert!(
                    ["counter", "gauge", "histogram"].contains(&kind),
                    "{name} is a {kind}"
                );
                assert_eq!(
                    name.ends_with("_total"),
                    kind == "counter",
                    "{name} is a {kind}: a counter's name ends in _total and no other's does"
                );
                assert!(named(name), "{name} is not a metric's name");
                assert!(
                    families.insert(name.into(), kind.into()).is_none(),
                    "{name} is announced twice"
                );
                family = Some((name.into(), kind.into(), 0));
                continue;
            }
            assert!(!line.starts_with('#'), "a comment of no known kind: {line}");
            let (name, labels, value) = sample(line);
            let (of, kind, seen) = family
                .as_mut()
                .unwrap_or_else(|| panic!("a sample before any family: {line}"));
            let suffix = name
                .strip_prefix(of.as_str())
                .unwrap_or_else(|| panic!("a sample of another family among {of}'s: {line}"));
            let expected: &[&str] = match kind.as_str() {
                "histogram" => &["_bucket", "_sum", "_count"],
                _ => &[""],
            };
            assert!(expected.contains(&suffix), "not one of {of}'s: {line}");
            assert_eq!(
                labels.contains_key("le"),
                suffix == "_bucket",
                "le is a bucket's label and no other's: {line}"
            );
            assert!(value.is_finite(), "{line}");
            assert!(kind == "gauge" || value >= 0.0, "{line}");
            *seen += 1;
            assert!(
                samples.insert((name, labels), value).is_none(),
                "a series twice: {line}"
            );
        }
        ended(&family);
        let read = Exposition { families, samples };
        read.histograms_add_up(page);
        read
    }

    /// One sample's value, if it is on the page.
    pub fn get(&self, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
        let labels = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.samples.get(&(name.to_string(), labels)).copied()
    }

    /// One sample's value, which the page has to have.
    pub fn value(&self, name: &str, labels: &[(&str, &str)]) -> f64 {
        self.get(name, labels)
            .unwrap_or_else(|| panic!("no {name}{labels:?} among {:#?}", self.of(name)))
    }

    /// Every sample of `name`, with its labels.
    pub fn of(&self, name: &str) -> Vec<(&Labels, f64)> {
        self.samples
            .iter()
            .filter(|((n, _), _)| n == name)
            .map(|((_, labels), value)| (labels, *value))
            .collect()
    }

    /// Every sample of `name`, added together.
    pub fn sum(&self, name: &str) -> f64 {
        self.of(name).iter().map(|(_, value)| value).sum()
    }

    /// The values `label` takes among `name`'s samples.
    pub fn values_of(&self, name: &str, label: &str) -> BTreeSet<&str> {
        self.of(name)
            .into_iter()
            .filter_map(|(labels, _)| labels.get(label).map(String::as_str))
            .collect()
    }

    /// Buckets in rising order and rising in count, the last of them `+Inf` and equal to the
    /// count, and a sum: for every histogram, under every set of labels it has.
    fn histograms_add_up(&self, page: &str) {
        for (family, _) in self.families.iter().filter(|(_, k)| *k == "histogram") {
            // From the text, because the order the buckets are written in is one of the rules.
            let mut buckets: BTreeMap<Labels, Vec<(f64, f64)>> = BTreeMap::new();
            // One that has a sum or a count and no bucket at all is still one to hold to them.
            for part in ["sum", "count"] {
                for (labels, _) in self.of(&format!("{family}_{part}")) {
                    buckets.entry(labels.clone()).or_default();
                }
            }
            let prefix = format!("{family}_bucket{{");
            for line in page.lines().filter(|l| l.starts_with(&prefix)) {
                let (_, mut labels, count) = sample(line);
                let le = labels.remove("le").expect(line);
                let le = match le.as_str() {
                    "+Inf" => f64::INFINITY,
                    le => le.parse().expect(line),
                };
                buckets.entry(labels).or_default().push((le, count));
            }
            for (labels, buckets) in buckets {
                assert!(
                    buckets
                        .windows(2)
                        .all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1),
                    "{family}{labels:?} is not cumulative: {buckets:?}"
                );
                let Some(&(f64::INFINITY, all)) = buckets.last() else {
                    panic!("{family}{labels:?} has no +Inf: {buckets:?}");
                };
                let labels = |name: &str| (format!("{family}_{name}"), labels.clone());
                assert_eq!(self.samples.get(&labels("count")), Some(&all), "{family}");
                assert!(self.samples.contains_key(&labels("sum")), "{family}");
            }
        }
    }
}

/// A family that is announced has samples.
fn ended(family: &Option<(String, String, usize)>) {
    if let Some((name, _, samples)) = family {
        assert!(*samples > 0, "{name} is announced and has no samples");
    }
}

fn named(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `name{label="value",…} number`, and nothing after the number: no timestamp.
fn sample(line: &str) -> (String, Labels, f64) {
    let mut labels = Labels::new();
    let end = line.find(['{', ' ']).expect(line);
    let name = &line[..end];
    assert!(named(name), "not a metric's name: {line}");
    let mut rest = &line[end..];
    if let Some(inside) = rest.strip_prefix('{') {
        rest = inside;
        loop {
            let (label, after) = rest.split_once("=\"").expect(line);
            assert!(named(label), "not a label's name: {line}");
            let mut value = String::new();
            let mut chars = after.char_indices();
            let close = loop {
                match chars.next().expect(line) {
                    (at, '"') => break at,
                    (_, '\\') => value.push(match chars.next().expect(line).1 {
                        'n' => '\n',
                        c @ ('\\' | '"') => c,
                        c => panic!("\\{c} escapes nothing: {line}"),
                    }),
                    (_, c) => value.push(c),
                }
            };
            assert!(
                labels.insert(label.to_string(), value).is_none(),
                "{label} twice: {line}"
            );
            rest = &after[close + 1..];
            match rest.strip_prefix(',') {
                Some(more) => rest = more,
                None => break,
            }
        }
        rest = rest.strip_prefix('}').expect(line);
    }
    let value = rest.strip_prefix(' ').expect(line);
    (name.to_string(), labels, value.parse().expect(line))
}
