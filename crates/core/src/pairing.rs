//! The link that hands a phone an agentbench server: its address and its token, in one string that a
//! QR code can carry. `agentbench://pair?url=https%3A%2F%2Fagentbench.example.com&token=…`.

const SCHEME: &str = "agentbench://pair";

/// Where a server is and the token that lets a window in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pairing {
    pub url: String,
    pub token: String,
    pub name: String,
    pub fp: String,
}

impl Pairing {
    /// The link, for a QR code or to paste.
    pub fn link(&self) -> String {
        let mut link = format!("{SCHEME}?url={}&token={}", escape(self.url.trim()), escape(self.token.trim()));
        if !self.name.trim().is_empty() {
            link.push_str(&format!("&name={}", escape(self.name.trim())));
        }
        if !self.fp.trim().is_empty() {
            link.push_str(&format!("&fp={}", escape(self.fp.trim())));
        }
        link
    }

    /// Reads a link made by [`Pairing::link`]. Anything else, or a link missing either part, is
    /// not a pairing.
    pub fn parse(text: &str) -> Option<Pairing> {
        let text = text.trim();
        let query = text.strip_prefix(SCHEME)?;
        let query = query.strip_prefix('?')?;
        let (mut url, mut token, mut name, mut fp) = (None, None, String::new(), String::new());
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=')?;
            match k {
                "url" => url = Some(unescape(v)?),
                "token" => token = Some(unescape(v)?),
                "name" => name = unescape(v)?,
                "fp" => fp = unescape(v)?,
                _ => {}
            }
        }
        let (url, token) = (url?, token?);
        (!url.trim().is_empty() && !token.trim().is_empty()).then_some(Pairing { url, token, name, fp })
    }
}

/// Percent-encodes everything but the characters a URL leaves alone.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn unescape(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_carries_the_address_and_token_and_reads_back() {
        let p =
            Pairing { url: "https://agentbench.harkin.network".into(), token: "a/b+c=d&e".into(), name: String::new(), fp: String::new() };
        let link = p.link();
        assert!(
            link.starts_with(
                "agentbench://pair?url=https%3A%2F%2Fagentbench.harkin.network&token="
            )
        );
        assert!(!link.contains("a/b"), "the token is escaped: {link}");
        assert_eq!(Pairing::parse(&link), Some(p));
    }

    #[test]
    fn anything_else_is_not_a_pairing() {
        assert_eq!(Pairing::parse("https://agentbench.example.com"), None);
        assert_eq!(Pairing::parse("agentbench://pair?url=http%3A%2F%2Fx"), None);
        assert_eq!(Pairing::parse("agentbench://pair?url=&token=t"), None);
        assert_eq!(Pairing::parse("agentbench://pair?url=%zz&token=t"), None);
        assert_eq!(Pairing::parse(""), None);
    }

    #[test]
    fn spaces_around_a_pasted_link_are_ignored() {
        let p = Pairing::parse("  agentbench://pair?token=t&url=http%3A%2F%2F10.0.0.2%3A7420\n")
            .unwrap();
        assert_eq!((p.url.as_str(), p.token.as_str()), ("http://10.0.0.2:7420", "t"));
    }

    #[test]
    fn a_named_link_carries_the_workspace_name() {
        let p = Pairing { url: "http://10.0.0.2:7420".into(), token: "t".into(), name: "build box".into(), fp: String::new() };
        let link = p.link();
        assert!(link.ends_with("&name=build%20box"), "{link}");
        assert_eq!(Pairing::parse(&link), Some(p));
        let old = Pairing::parse("agentbench://pair?url=http%3A%2F%2Fx&token=t").unwrap();
        assert_eq!(old.name, "");
    }

    #[test]
    fn a_link_carries_the_certificate_fingerprint_and_an_old_link_has_none() {
        let p = Pairing { url: "https://10.0.0.2:7420".into(), token: "t".into(), name: "box".into(), fp: "AB:CD:01:23".into() };
        let link = p.link();
        assert!(link.contains("&fp=AB%3ACD%3A01%3A23"), "{link}");
        assert_eq!(Pairing::parse(&link), Some(p));
        let old = Pairing::parse("agentbench://pair?url=https%3A%2F%2Fx&token=t&name=n").unwrap();
        assert_eq!(old.fp, "");
    }
}
