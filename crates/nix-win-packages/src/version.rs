use std::cmp::Ordering;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Text(String),
    Number(u128),
}

const SEPARATORS: [char; 5] = ['.', '-', '_', '+', ' '];

fn parts(version: &str) -> Vec<Part> {
    let version = version.trim();
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
    let mut parts = Vec::new();
    for piece in version.split(SEPARATORS) {
        let mut rest = piece;
        while let Some(first) = rest.chars().next() {
            let digits = first.is_ascii_digit();
            let end = rest
                .find(|c: char| c.is_ascii_digit() != digits)
                .unwrap_or(rest.len());
            let (run, tail) = rest.split_at(end);
            parts.push(match run.parse() {
                Ok(number) if digits => Part::Number(number),
                _ => Part::Text(run.to_ascii_lowercase()),
            });
            rest = tail;
        }
    }
    parts
}

fn is_prerelease(text: &str) -> bool {
    ["alpha", "beta", "dev", "nightly", "pre", "preview", "rc"].contains(&text)
}

fn compare_part(a: Option<&Part>, b: Option<&Part>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(b),
        (Some(Part::Number(number)), None) => number.cmp(&0),
        (Some(Part::Text(text)), None) if is_prerelease(text) => Ordering::Less,
        (Some(Part::Text(_)), None) => Ordering::Greater,
        (None, Some(_)) => compare_part(b, a).reverse(),
        (None, None) => Ordering::Equal,
    }
}

/// Whether the version is numbers with a dot between each two, so that more `.0` at its end is the same.
fn is_plain(parts: &[Part], separators: &str) -> bool {
    parts.iter().all(|part| matches!(part, Part::Number(_)))
        && separators.bytes().all(|separator| separator == b'.')
        && separators.len() + 1 == parts.len()
}

/// Order two versions by their numbers; `1.0` equals `1.0.0`, and `1.0-beta` comes before `1.0`.
/// `1.0-1` and `1.0.1` are not equal, though which is newer can't be told.
pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    let separators = |version: &str| version.trim().matches(SEPARATORS).collect::<String>();
    let (first, second) = (separators(a), separators(b));
    let (a, b) = (parts(a), parts(b));
    let order = (0..a.len().max(b.len()))
        .map(|i| compare_part(a.get(i), b.get(i)))
        .chain(first.chars().zip(second.chars()).map(|(a, b)| a.cmp(&b)))
        .find(|order| order.is_ne());
    if let Some(order) = order {
        return order;
    }
    if is_plain(&a, &first) && is_plain(&b, &second) {
        return Ordering::Equal;
    }
    (a.len(), first.len()).cmp(&(b.len(), second.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_versions() {
        for (older, newer) in [
            ("1.9", "1.10"),
            ("1.0", "1.0.1"),
            ("1.0-beta.2", "1.0"),
            ("1.0-beta", "1.0-rc.1"),
            ("162.0.1", "162.0.2"),
            ("3.0.9", "3.0.9a"),
            ("2.9", "20250101"),
        ] {
            assert_eq!(compare(older, newer), Ordering::Less, "{older} {newer}");
            assert_eq!(compare(newer, older), Ordering::Greater, "{newer} {older}");
        }
        let order = compare("1.0-1", "1.0.1");
        assert_ne!(order, Ordering::Equal);
        assert_eq!(order, compare("1.0.1", "1.0-1").reverse());
        for (a, b) in [("1.0", "1.0.0"), ("v1.2", "1.2"), ("1.2.3", "1.2.3")] {
            assert_eq!(compare(a, b), Ordering::Equal, "{a} {b}");
        }
        for (shorter, longer) in [
            ("1.2-beta", "1.2-beta.0"),
            ("1.2-beta", "1.2-beta0"),
            ("1.2-beta.0", "1.2-beta.0.0"),
            ("1.2.3a", "1.2.3a.0"),
            ("1.0", "1.0-0"),
            ("1.0", "1.0."),
            ("1.0-1", "1.0-1.0"),
        ] {
            let order = compare(shorter, longer);
            assert_eq!(order, Ordering::Less, "{shorter} {longer}");
            assert_eq!(compare(longer, shorter), Ordering::Greater);
        }
    }
}
