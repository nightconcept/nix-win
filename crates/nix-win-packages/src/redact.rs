//! Takes credentials out of text before it is shown.

/// Drop the user part and the query of every URL in `text`.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>' | '`'))
            .unwrap_or(after.len());
        let (url, tail) = after.split_at(end);
        let host_end = url.find(['/', '?', '#']).unwrap_or(url.len());
        // A password may hold an @ or a slash that was not escaped, so the last @ counts first.
        let last = url.rfind('@').filter(|&at| url[..at].contains(':'));
        let user_end = last.or_else(|| url[..host_end].rfind('@'));
        let shown = user_end.map_or(url, |at| &url[at + 1..]);
        match shown.split_once('?') {
            Some((path, _)) => {
                out.push_str(path);
                out.push_str("?…");
            }
            None => out.push_str(shown),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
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
        assert_eq!(redact("https://h/x?access_token=abc y"), "https://h/x?… y");
    }

    #[test]
    fn leaves_plain_text_and_urls_alone() {
        for text in ["no url, me@example.com", "https://h/a/b and ssh://h/c"] {
            assert_eq!(redact(text), text);
        }
    }
}
