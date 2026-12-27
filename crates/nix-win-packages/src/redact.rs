//! Takes credentials out of text before it is shown.
//!
//! A copy of nix-win-core's, which would bring its downloads and archives along, with one fix of its own:
//! a password that holds an @ and a slash.

use anyhow::{Result, anyhow};

/// The error's whole chain in one message, without credentials. For each public function whose errors
/// can quote the config or a program.
pub(crate) fn clean<T>(result: Result<T>) -> Result<T> {
    result.map_err(|error| anyhow!(redact(&format!("{error:#}"))))
}

/// Drop the user part and the query of every URL in `text`.
pub fn redact(text: &str) -> String {
    let ends_url = |c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>' | '`');
    drop_logins(text)
        .split_inclusive(ends_url)
        .map(|part| {
            let word = part.trim_end_matches(ends_url);
            format!("{}{}", redact_word(word), &part[word.len()..])
        })
        .collect()
}

/// A login may hold a quote, which would otherwise end the URL before its @.
fn drop_logins(text: &str) -> String {
    let mut parts = text.split("://");
    let mut out = parts.next().unwrap_or("").to_string();
    for part in parts {
        let host_end = part
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(part.len());
        let word_end = part.find(char::is_whitespace).unwrap_or(part.len());
        let user_end = match part[..host_end].rfind('@') {
            // A password may hold an @ and then a slash that were not escaped.
            Some(at) if part[..at].contains(':') => part[..word_end].rfind('@'),
            at => at,
        };
        let user_end = user_end.map_or(0, |at| at + 1);
        out.push_str("://");
        out.push_str(&part[user_end..]);
    }
    out
}

fn redact_word(word: &str) -> String {
    if let Some(at) = word.find("://") {
        let (scheme, url) = word.split_at(at + 3);
        return format!("{scheme}{}", redact_url(url));
    }
    let scheme = word.split(':').next().unwrap_or("");
    let is_scheme = scheme.len() > 1
        && scheme.len() < word.len()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if is_scheme && word.contains('=') {
        without_query(word)
    } else {
        word.to_string()
    }
}

fn redact_url(url: &str) -> String {
    let ends_host = ['/', '?', '#'];
    let host_end = url.find(ends_host).unwrap_or(url.len());
    // A password may hold one of these that was not escaped, so look for the last @ too.
    let user_end = url[..host_end].rfind('@').or_else(|| {
        let at = url.rfind('@')?;
        url[..at].contains([':', '?', '#']).then_some(at)
    });
    let shown = user_end.map_or(url, |at| &url[at + 1..]);
    let host = shown.split(ends_host).next().unwrap_or("");
    // No port has letters: this is a login whose end, with the @, was cut off.
    let is_login = !host.starts_with('[')
        && host.split_once(':').is_some_and(|(_, port)| {
            let port = port.trim_end_matches(['.', ',', ';', ':', ')', ']', '}']);
            !port.chars().all(|c| c.is_ascii_digit())
        });
    if is_login {
        return "…".to_string();
    }
    let shown = without_query(shown);
    match shown.find("://") {
        Some(_) => redact_word(&shown),
        None => shown,
    }
}

fn without_query(url: &str) -> String {
    let secret = url
        .find('?')
        .or_else(|| url.find('#').filter(|at| url[*at..].contains('=')));
    match secret {
        Some(at) => format!("{}…", &url[..=at]),
        None => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_users_passwords_and_queries() {
        assert_eq!(
            redact("fatal: unable to access 'https://me:s3cret@forge.example/a.git/': 403"),
            "fatal: unable to access 'https://forge.example/a.git/': 403"
        );
        assert_eq!(redact("https://token@h/x"), "https://h/x");
        assert_eq!(redact("https://me:a/b@h/x"), "https://h/x");
        assert_eq!(redact("https://me:p@ss/word@h/x"), "https://h/x");
        assert_eq!(redact("https://token@h/x@y"), "https://h/x@y");
        assert_eq!(redact("https://me:p@s#s@h/x"), "https://h/x");
        assert_eq!(redact("https://h/x?access_token=abc y"), "https://h/x?… y");
    }

    #[test]
    fn no_error_of_any_manager_shows_a_login() {
        use crate::{Activation, npm, scoop, winget};
        let secret = "https://me:s3cret@h/x y";
        let app = |bucket: &str, name: &str| scoop::App {
            bucket: bucket.into(),
            name: name.into(),
            hold: None,
        };
        let bucket = |name: &str| scoop::Bucket {
            name: name.into(),
            url: "https://h/main".into(),
            rev: "0".repeat(40),
        };
        let mut errors = Vec::new();
        for (apps, buckets, keep_data) in [
            (vec![app("main", secret)], vec![bucket("main")], vec![]),
            (vec![app(secret, "app")], vec![], vec![]),
            (vec![], vec![bucket(secret)], vec![]),
            (vec![], vec![], vec![secret.to_string()]),
        ] {
            let desired = scoop::Desired {
                apps,
                buckets,
                keep_data,
                ..scoop::Desired::default()
            };
            errors.extend(desired.validate().err());
            let observed = scoop::Observed::default();
            errors.extend(scoop::compare(&desired, &observed, Activation::Switch).err());
        }
        let package = |id: &str, source: &str, version: &str| winget::Package {
            id: id.into(),
            version: Some(version.into()),
            source: source.into(),
            allow_downgrade: false,
        };
        for (packages, absent) in [
            (vec![package("https://s3cret@h", "winget", "1")], vec![]),
            (vec![], vec![secret.to_string()]),
        ] {
            let desired = winget::Desired {
                packages,
                absent,
                ..winget::Desired::default()
            };
            errors.extend(desired.validate().err());
            errors.extend(winget::compare(&desired, &winget::Observed::default()).err());
        }
        for (name, version) in [(secret, "1.0.0"), ("a", secret)] {
            let desired = npm::Desired {
                packages: vec![npm::Package {
                    name: name.into(),
                    version: version.into(),
                }],
                ..npm::Desired::default()
            };
            errors.extend(desired.validate().err());
            errors.extend(npm::compare(&desired, &npm::Observed::default()).err());
        }
        assert_eq!(errors.len(), 16);
        for error in errors {
            let shown = format!("{error} {error:#} {error:?}");
            assert!(!shown.contains("s3cret"), "{shown}");
        }
    }

    #[test]
    fn no_form_of_a_url_shows_its_secret() {
        for text in [
            "https://h/a,https://me:s3cret@h/b",
            "https://me:x@h/a,https://me:s3cret@h/b",
            "https://h/x#access_token=s3cret",
            "github:o/r?token=s3cret",
            "cut off: \"https://me:s3cret\"",
            "cut off: https://me:s3cret… (12 more)",
            "https://me:s3#cret@h/x",
            "https://me:s3?cret@h/x",
            "https://me:a's3cret@h/x",
            "'https://me:a\"s3cret@h/x'",
        ] {
            let shown = redact(text);
            assert!(!shown.contains("cret") && !shown.contains("s3"), "{shown}");
        }
    }

    #[test]
    fn leaves_plain_text_and_urls_alone() {
        for text in [
            "no url, me@example.com",
            "https://h/a/b and ssh://h/c",
            "http://h:8080/x and http://[::1]:80/",
            "file:///C:/a/b.json",
            "(see https://h:8080), https://h/x?… and https://…",
            "https://h/manual/#a-heading",
            r"error: what? 'C:\a b\c' => D:/x",
            "two\n  lines\n",
        ] {
            assert_eq!(redact(text), text);
        }
    }
}
