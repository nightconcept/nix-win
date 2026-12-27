//! Takes credentials out of text before it is shown.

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
        let user_end = part[..host_end].rfind('@').map_or(0, |at| at + 1);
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
        assert_eq!(redact("https://h/x?access_token=abc y"), "https://h/x?… y");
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
