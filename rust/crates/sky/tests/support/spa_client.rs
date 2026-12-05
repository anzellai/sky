//! A Sky.Spa client for the flow tests, honest the way the wasm client is.
//!
//! WHY THIS EXISTS. Since v0.33.0 the backend checks what each
//! `/_rpc/<Msg>` request carries (docs/skyspa/auto-split.md §30): a signed
//! value comes with the tag the server sent, the request carries the page
//! token the server minted, and a Msg nothing on the page builds is refused.
//! A test that posts a bare JSON body with curl is a forged request, and the
//! backend answers it 400 or 409 by design. A test of anything else must send
//! what a real page sends.
//!
//! `SpaTab` keeps what the wasm client keeps (runtime-go/rt/spa_trust_client.go):
//! the `sky_spa` cookie, the page token (`<meta name="sky-page">` of the
//! server render, then `X-Sky-Page` of each answer) and the last three tags of
//! each source (`<meta name="sky-tags">`, then `X-Sky-Tags`). It sends them on
//! every request, with the wire hash the split recorded. A test of a refusal
//! builds its forged request from the same tab, so only the forged part
//! differs from an honest one.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// How many tags of one source the client keeps (spaClientTagsPerSource).
const TAGS_PER_SOURCE: usize = 3;

/// One HTTP answer. Header names are lower case; a repeated header's values
/// are joined with a newline.
#[derive(Debug, Default, Clone)]
pub struct Answer {
    pub status: u32,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// The raw header block in lower case, `name: value` per line (the shape
    /// the older curl helpers returned).
    pub fn head(&self) -> String {
        self.headers
            .iter()
            .flat_map(|(k, v)| v.lines().map(move |l| format!("{k}: {l}")))
            .collect::<Vec<_>>()
            .join("\n")
            .to_ascii_lowercase()
    }
}

/// One plain HTTP/1.1 request; the connection closes after the answer.
pub fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Answer {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return Answer::default();
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    if s.write_all(req.as_bytes()).is_err() {
        return Answer::default();
    }
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let raw = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let mut headers = BTreeMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            headers
                .entry(k)
                .and_modify(|e: &mut String| {
                    e.push('\n');
                    e.push_str(&v)
                })
                .or_insert(v);
        }
    }
    let chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    Answer {
        status,
        headers,
        body: if chunked {
            dechunk(body)
        } else {
            body.to_string()
        },
    }
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

/// The content of `<meta name="{name}" content="…">` in `html`, "" when absent.
pub fn meta(html: &str, name: &str) -> String {
    let key = format!("name=\"{name}\" content=\"");
    let Some(i) = html.find(&key) else {
        return String::new();
    };
    let rest = &html[i + key.len()..];
    rest[..rest.find('"').unwrap_or(0)].to_string()
}

/// One open page of a split backend.
#[derive(Clone, Debug, Default)]
pub struct SpaTab {
    pub port: u16,
    /// `sky_spa=<token>` (or "" before the server sets one), plus any other
    /// cookie the test adds.
    pub cookie: String,
    /// The page token, "" before the server mints one.
    pub page: String,
    /// Per source id, its newest tags (newest last), in first-seen order.
    pub tags: Vec<(String, Vec<String>)>,
    /// The `X-Sky-Wire` value a current client sends ("" for a legacy page).
    pub wire: String,
}

impl SpaTab {
    /// A tab that has not loaded a page: no token, no tags. Its first RPC
    /// starts a page when it carries no signed value (a page with no server
    /// render).
    pub fn blank(port: u16, wire: &str) -> SpaTab {
        SpaTab {
            port,
            wire: wire.to_string(),
            ..SpaTab::default()
        }
    }

    /// Load `path` as the browser does and keep the page token, the tags and
    /// the cookie the server render sends.
    pub fn open(port: u16, path: &str, wire: &str) -> (SpaTab, Answer) {
        let mut tab = SpaTab::blank(port, wire);
        let a = tab.get(path);
        tab.seed(&meta(&a.body, "sky-page"), &meta(&a.body, "sky-tags"));
        (tab, a)
    }

    /// Load `path` again, as the client does after an answer that changed the
    /// signed session (`X-Sky-Status: reload`): the cookie stays, the page
    /// token and the tags are the new page's.
    pub fn reload(&mut self, path: &str) -> Answer {
        self.page.clear();
        self.tags.clear();
        let a = self.get(path);
        self.seed(&meta(&a.body, "sky-page"), &meta(&a.body, "sky-tags"));
        a
    }

    /// A GET with the tab's cookie.
    pub fn get(&mut self, path: &str) -> Answer {
        let cookie = self.cookie.clone();
        let mut h: Vec<(&str, &str)> = Vec::new();
        if !cookie.is_empty() {
            h.push(("Cookie", &cookie));
        }
        let a = http(self.port, "GET", path, &h, "");
        self.take_cookies(&a);
        a
    }

    fn seed(&mut self, page: &str, tags: &str) {
        if !page.is_empty() {
            self.page = page.to_string();
        }
        for t in tags.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let Some((id, _)) = t.split_once('.') else {
                continue;
            };
            let i = match self.tags.iter().position(|(s, _)| s == id) {
                Some(i) => i,
                None => {
                    self.tags.push((id.to_string(), Vec::new()));
                    self.tags.len() - 1
                }
            };
            let cur = &mut self.tags[i].1;
            if cur.iter().any(|x| x == t) {
                continue;
            }
            cur.push(t.to_string());
            if cur.len() > TAGS_PER_SOURCE {
                cur.remove(0);
            }
        }
    }

    fn take_cookies(&mut self, a: &Answer) {
        let Some(c) = a.header("set-cookie") else {
            return;
        };
        for line in c.lines() {
            let Some(v) = line.strip_prefix("sky_spa=") else {
                continue;
            };
            let v = v.split(';').next().unwrap_or("");
            let mut kept: Vec<String> = self
                .cookie
                .split("; ")
                .filter(|c| !c.is_empty() && !c.starts_with("sky_spa="))
                .map(String::from)
                .collect();
            if !v.is_empty() {
                kept.push(format!("sky_spa={v}"));
            }
            self.cookie = kept.join("; ");
        }
    }

    /// The `X-Sky-Tags` value the tab sends.
    pub fn tag_header(&self) -> String {
        self.tags
            .iter()
            .flat_map(|(_, t)| t.iter().cloned())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// An honest `POST /_rpc/<msg>`: the tab's cookie, token, tags and wire
    /// hash, plus `extra` headers. A 200 answer updates the token, the tags
    /// and the cookie, as the client does.
    pub fn rpc(&mut self, msg: &str, body: &str, extra: &[(&str, &str)]) -> Answer {
        let path = if msg.starts_with('/') {
            msg.to_string()
        } else {
            format!("/_rpc/{msg}")
        };
        let a = self.post_raw(&path, body, extra, &self.page.clone(), &self.tag_header());
        if a.status == 200 {
            self.seed(
                a.header("x-sky-page").unwrap_or(""),
                a.header("x-sky-tags").unwrap_or(""),
            );
        }
        self.take_cookies(&a);
        a
    }

    /// A `POST` with the given token and tags, for a test of a refusal.
    pub fn post_raw(
        &self,
        path: &str,
        body: &str,
        extra: &[(&str, &str)],
        page: &str,
        tags: &str,
    ) -> Answer {
        let mut h: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
        if !self.wire.is_empty() {
            h.push(("X-Sky-Wire", &self.wire));
        }
        if !page.is_empty() {
            h.push(("X-Sky-Page", page));
        }
        if !tags.is_empty() {
            h.push(("X-Sky-Tags", tags));
        }
        if !self.cookie.is_empty() {
            h.push(("Cookie", &self.cookie));
        }
        h.extend_from_slice(extra);
        http(self.port, "POST", path, &h, body)
    }
}
