//! The backend address a native client shell loads.
//!
//! A Sky.Spa client built for `mobile:ios`, `mobile:android` or a `desktop`
//! shell is a thin native web view over the wasm client, which the backend
//! serves over HTTP. The shell must know that backend's address, and for the
//! phone shells it must know it at BUILD time: a phone cannot read the build
//! machine's environment, and it cannot reach the build machine's `localhost`.
//!
//! Resolution order (first wins):
//!
//! 1. `SKY_APP_URL` in the build environment;
//! 2. `App.withAppUrl "<url>"` on the entry's `App` value, read statically by
//!    the build (`project::app_entry::builder_string_arg`);
//! 3. the default: `http://localhost:<PORT>/` (iOS simulator, which shares the
//!    host network), `http://10.0.2.2:<PORT>/` (Android emulator's alias for the
//!    host), `http://127.0.0.1:<PORT>/` (desktop), with `PORT` read at build
//!    time and 8951 when it is unset or not a port.
//!
//! A set value must be an absolute `http://` or `https://` URL with a host. It
//! is normalised (scheme and host lower-cased, a trailing `/` added to a bare
//! path) and baked into the shell source. The desktop shell can also read
//! `SKY_APP_URL` at run time, because it runs on the machine that sets it.
//!
//! `App.withBundledClient` replaces all three: the shell carries the built
//! client inside the app bundle and loads it from a private in-app origin
//! ([`Source::Bundled`], [`bundled_origin`]). It needs no backend, so an
//! address from `SKY_APP_URL` or `App.withAppUrl` beside it is an error.

pub const ENV_VAR: &str = "SKY_APP_URL";
pub const BUILDER: &str = "App.withAppUrl";
/// Internal flag the Std.App build passes to its generated frontend leg, which
/// no longer has the user's entry to read the builder from.
pub const BUILDER_FLAG: &str = "--builder-app-url=";
pub const DEFAULT_PORT: u16 = 8951;
/// The builder that bundles the client into the native shell.
pub const BUNDLED_BUILDER: &str = "App.withBundledClient";
/// The value the build hands along its `builder_app_url` channel (and the
/// frontend leg's `--builder-app-url=` flag) for a bundled client. It is not a
/// URL, so no `App.withAppUrl` value can be mistaken for it (the builder's
/// value is refused unless it is an http or https URL).
pub const BUNDLED_SENTINEL: &str = "sky-bundled-client";
/// The scheme and host of the iOS and macOS in-app origin (WKURLSchemeHandler).
pub const IOS_BUNDLED_ORIGIN: &str = "sky-app://app/";
/// The Android in-app origin: a host the shell's WebViewClient answers from the
/// APK's assets (`appassets.androidplatform.net` is the host Android reserves
/// for this, as androidx WebViewAssetLoader uses it). It is https, so the page
/// is a secure context.
pub const ANDROID_BUNDLED_ORIGIN: &str = "https://appassets.androidplatform.net/";
/// The desktop in-app origin. The window serves the client from a loopback
/// listener on a port the runtime picks per app (Webview.bundled), so the
/// address here is only the summary's label.
pub const DESKTOP_BUNDLED_ORIGIN: &str = "http://127.0.0.1/";
/// The directory of the bundled client inside the app (iOS `.app`, macOS
/// `Contents/Resources`, the desktop binary's folder) and under the Android
/// APK's `assets/`.
pub const BUNDLED_DIR: &str = "sky-client";

/// The native shell that embeds the backend address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Ios,
    Android,
    Desktop,
}

impl Shell {
    /// The shell for a frontend-shell name (`target::Target::frontend_shell`).
    /// `web` and `tablet` stage a web bundle only and embed no address.
    pub fn from_frontend_shell(s: &str) -> Option<Shell> {
        match s {
            "ios" => Some(Shell::Ios),
            "android" => Some(Shell::Android),
            "desktop" => Some(Shell::Desktop),
            _ => None,
        }
    }

    fn default_host(self) -> &'static str {
        match self {
            Shell::Ios => "localhost",
            Shell::Android => "10.0.2.2",
            Shell::Desktop => "127.0.0.1",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Shell::Ios => "iOS",
            Shell::Android => "Android",
            Shell::Desktop => "desktop",
        }
    }
}

/// Where the resolved address came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Env,
    Builder,
    Default {
        port: u16,
    },
    /// `App.withBundledClient`: the client is inside the app bundle.
    Bundled,
}

/// A resolved, validated backend address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUrl {
    /// The normalised URL the shell loads.
    pub url: String,
    /// `http` or `https`.
    pub scheme: String,
    /// The host, lower-cased (an IPv6 literal keeps its brackets).
    pub host: String,
    pub source: Source,
    pub shell: Shell,
}

impl AppUrl {
    /// The label of the source, as the build summary prints it.
    pub fn source_label(&self) -> String {
        match &self.source {
            Source::Env => ENV_VAR.to_string(),
            Source::Builder => BUILDER.to_string(),
            Source::Default { port } => format!("default, PORT={port}"),
            Source::Bundled => BUNDLED_BUILDER.to_string(),
        }
    }

    /// `loads <url> (<source>)` for the build summary.
    pub fn summary(&self) -> String {
        if self.is_bundled() {
            let from = match self.shell {
                Shell::Desktop => "its own loopback listener".to_string(),
                _ => self.url.clone(),
            };
            return format!(
                "loads the client bundled inside the app from {from} ({}); it needs no backend",
                self.source_label()
            );
        }
        format!("loads {} ({})", self.url, self.source_label())
    }

    /// True when the shell carries the client itself (`App.withBundledClient`).
    pub fn is_bundled(&self) -> bool {
        matches!(self.source, Source::Bundled)
    }

    /// True for a host the development defaults already cover.
    pub fn is_local(&self) -> bool {
        matches!(
            self.host.as_str(),
            "localhost" | "127.0.0.1" | "10.0.2.2" | "[::1]"
        )
    }

    /// Why a store release may not load this host, or `None` when it may.
    /// A release refuses every address a user's device resolves to itself or
    /// cannot reach: loopback in any spelling (`127.0.0.2`, `127.1`,
    /// `[0:0:0:0:0:0:0:1]`, `localhost.`, `app.localhost`), the unspecified
    /// address, link-local, the Android emulator's host alias, and the
    /// private ranges (RFC 1918, carrier-grade NAT, IPv6 unique-local). An
    /// internal deployment names its backend by a host name instead (F-4).
    pub fn release_unreachable_reason(&self) -> Option<&'static str> {
        if self.is_bundled() {
            return None;
        }
        let host = self
            .host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if host == "localhost" || host.ends_with(".localhost") {
            return Some("a loopback name");
        }
        if let Some(v4) = parse_inet_aton(&host) {
            return v4_reason(v4);
        }
        if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4_reason(v4);
            }
            let seg = v6.segments();
            return if v6.is_loopback() {
                Some("a loopback address")
            } else if v6.is_unspecified() {
                Some("the unspecified address")
            } else if seg[0] & 0xffc0 == 0xfe80 {
                Some("a link-local address")
            } else if seg[0] & 0xfe00 == 0xfc00 {
                Some("a private (unique-local) address")
            } else {
                None
            };
        }
        None
    }

    /// The host that needs a cleartext exception: plain `http` to a host that
    /// is not local. `None` for `https` and for the local development hosts.
    pub fn cleartext_host(&self) -> Option<&str> {
        if self.scheme == "http" && !self.is_local() && !self.is_bundled() {
            Some(self.host.trim_start_matches('[').trim_end_matches(']'))
        } else {
            None
        }
    }

    /// The warning a plain-http remote address earns.
    pub fn cleartext_warning(&self) -> Option<String> {
        let host = self.cleartext_host()?;
        Some(format!(
            "warning: the {} shell loads plain http from `{host}` ({}). The build permits \
             cleartext for exactly that host so the app can load it, but traffic is not \
             encrypted. A production device build should use an https:// address.",
            self.shell.label(),
            self.source_label()
        ))
    }
}

/// Why a release may not load an IPv4 address (see
/// [`AppUrl::release_unreachable_reason`]).
fn v4_reason(ip: std::net::Ipv4Addr) -> Option<&'static str> {
    let o = ip.octets();
    if ip.is_loopback() {
        Some("a loopback address")
    } else if ip.is_unspecified() || o[0] == 0 {
        Some("the unspecified address")
    } else if ip.is_link_local() {
        Some("a link-local address")
    } else if o == [10, 0, 2, 2] {
        Some("the Android emulator's alias for the development machine")
    } else if ip.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64) {
        Some("a private network address")
    } else {
        None
    }
}

/// Parse an IPv4 address the way the platform resolvers do (`inet_aton`):
/// one to four parts, each decimal, octal (`0` prefix) or hex (`0x`), the last
/// part filling the remaining bytes. So `127.1` and `0x7f.1` are `127.0.0.1`.
/// `None` for anything that is not such an address (a host name).
fn parse_inet_aton(host: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums: Vec<u64> = Vec::with_capacity(parts.len());
    for p in &parts {
        let n = if let Some(h) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
            if h.is_empty() {
                0
            } else {
                u64::from_str_radix(h, 16).ok()?
            }
        } else if p.len() > 1 && p.starts_with('0') {
            u64::from_str_radix(&p[1..], 8).ok()?
        } else {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u64>().ok()?
        };
        nums.push(n);
    }
    let last = *nums.last()?;
    let head = &nums[..nums.len() - 1];
    if head.iter().any(|n| *n > 255) {
        return None;
    }
    let rest_bits = 8 * (4 - head.len() as u32);
    if rest_bits < 64 && last >= (1u64 << rest_bits) {
        return None;
    }
    let mut v: u32 = 0;
    for (i, n) in head.iter().enumerate() {
        v |= (*n as u32) << (24 - 8 * i as u32);
    }
    v |= last as u32;
    Some(std::net::Ipv4Addr::from(v))
}

/// `PORT` as the generated backend reads it: a port number, else 8951.
pub fn parse_port(port: Option<&str>) -> u16 {
    port.and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_PORT)
}

/// Resolve the address for `shell` from the build environment's
/// `SKY_APP_URL` (`env`), the statically read builder value (`builder`) and
/// the build environment's `PORT` (`port`).
pub fn resolve(
    shell: Shell,
    env: Option<&str>,
    builder: Option<&str>,
    port: Option<&str>,
) -> Result<AppUrl, String> {
    if builder == Some(BUNDLED_SENTINEL) {
        if let Some(v) = env {
            return Err(format!(
                "{BUNDLED_BUILDER} carries the client inside the app, so it loads no backend, \
                 but {ENV_VAR} = {v:?} is set at build time. Unset {ENV_VAR}, or remove \
                 {BUNDLED_BUILDER} to load the client from that backend."
            ));
        }
        return Ok(bundled_origin(shell));
    }
    if let Some(v) = env {
        return validate(v, Source::Env, shell);
    }
    if let Some(v) = builder {
        return validate(v, Source::Builder, shell);
    }
    let port = parse_port(port);
    let host = shell.default_host();
    Ok(AppUrl {
        url: format!("http://{host}:{port}/"),
        scheme: "http".to_string(),
        host: host.to_string(),
        source: Source::Default { port },
        shell,
    })
}

/// The in-app origin a shell serves its bundled client from.
pub fn bundled_origin(shell: Shell) -> AppUrl {
    let (url, scheme, host) = match shell {
        Shell::Ios => (IOS_BUNDLED_ORIGIN, "sky-app", "app"),
        Shell::Android => (
            ANDROID_BUNDLED_ORIGIN,
            "https",
            "appassets.androidplatform.net",
        ),
        Shell::Desktop => (DESKTOP_BUNDLED_ORIGIN, "http", "127.0.0.1"),
    };
    AppUrl {
        url: url.to_string(),
        scheme: scheme.to_string(),
        host: host.to_string(),
        source: Source::Bundled,
        shell,
    }
}

/// [`resolve`] against this process's environment.
pub fn resolve_from_process(shell: Shell, builder: Option<&str>) -> Result<AppUrl, String> {
    let env = match std::env::var(ENV_VAR) {
        Ok(v) => Some(v),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!("{ENV_VAR} is not valid UTF-8"))
        }
    };
    let port = std::env::var("PORT").ok();
    resolve(shell, env.as_deref(), builder, port.as_deref())
}

/// Characters a URL must percent-encode, refused rather than guessed at.
fn is_refused_char(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '}' | '|')
}

fn validate(raw: &str, source: Source, shell: Shell) -> Result<AppUrl, String> {
    let origin = match source {
        Source::Env => ENV_VAR,
        _ => BUILDER,
    };
    let refuse = |why: String| {
        Err(format!(
            "{origin} = {raw:?} is not a backend address the native shell can load: {why}. \
             Give an absolute http:// or https:// URL with a host, for example \
             \"https://example.test/\"."
        ))
    };
    let t = raw.trim();
    if t.is_empty() {
        return refuse("it is empty".to_string());
    }
    if let Some(c) = t.chars().find(|c| is_refused_char(*c)) {
        return refuse(format!(
            "it contains {c:?}, which a URL must percent-encode"
        ));
    }
    let Some((scheme, rest)) = t.split_once("://") else {
        return refuse("it has no http:// or https:// scheme".to_string());
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return refuse(format!("the scheme `{scheme}` is not http or https"));
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    if authority.is_empty() {
        return refuse("it has no host".to_string());
    }
    if authority.contains('@') {
        return refuse(
            "it carries user credentials, which do not belong in an address baked into an app"
                .to_string(),
        );
    }
    let (host, port) = if let Some(after) = authority.strip_prefix('[') {
        let Some((inner, after_bracket)) = after.split_once(']') else {
            return refuse("its IPv6 host has no closing `]`".to_string());
        };
        if inner.is_empty()
            || !inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return refuse(format!("`[{inner}]` is not an IPv6 address"));
        }
        let port = match after_bracket {
            "" => None,
            p => match p.strip_prefix(':') {
                Some(p) => Some(p),
                None => return refuse(format!("unexpected `{p}` after the host")),
            },
        };
        (format!("[{}]", inner.to_ascii_lowercase()), port)
    } else {
        let (h, p) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if h.is_empty() {
            return refuse("it has no host".to_string());
        }
        if !h
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_')
            || h.starts_with('.')
            || h.starts_with('-')
        {
            return refuse(format!("`{h}` is not a host name"));
        }
        (h.to_ascii_lowercase(), p)
    };
    let port_part = match port {
        None => String::new(),
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n != 0 && p.chars().all(|c| c.is_ascii_digit()) => format!(":{n}"),
            _ => return refuse(format!("`{p}` is not a port number (1-65535)")),
        },
    };
    // Normalise the path: a bare origin gets `/`, and a path with no query or
    // fragment gets a trailing `/`, so the shell always loads a directory URL
    // the backend's relative asset paths resolve against.
    let tail = if tail.is_empty() {
        "/".to_string()
    } else if tail.starts_with('?') || tail.starts_with('#') {
        format!("/{tail}")
    } else if !tail.contains(['?', '#']) && !tail.ends_with('/') {
        format!("{tail}/")
    } else {
        tail.to_string()
    };
    Ok(AppUrl {
        url: format!("{scheme}://{host}{port_part}{tail}"),
        scheme,
        host,
        source,
        shell,
    })
}

/// A Swift string literal (quotes included).
pub fn swift_string_literal(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A Java string literal (quotes included).
pub fn java_string_literal(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A Sky string literal (quotes included).
pub fn sky_string_literal(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The `NSAppTransportSecurity` entry of the iOS `Info.plist`. Local
/// networking stays allowed (the simulator loads a host backend); a plain-http
/// remote host gets an `NSExceptionDomains` entry for exactly that host.
pub fn ios_ats_plist(u: &AppUrl) -> String {
    let mut out = String::from(
        "\n    <!-- Cleartext to local development hosts (the simulator loads a backend\n         \
         on the host). A production backend uses https. -->\n    \
         <key>NSAppTransportSecurity</key>\n    <dict>\n        \
         <key>NSAllowsLocalNetworking</key><true/>",
    );
    if let Some(host) = u.cleartext_host() {
        out.push_str(&format!(
            "\n        <!-- The backend address is plain http (App.withAppUrl / SKY_APP_URL):\n             \
             allow cleartext for exactly that host. -->\n        \
             <key>NSExceptionDomains</key>\n        <dict>\n            \
             <key>{h}</key>\n            <dict>\n                \
             <key>NSExceptionAllowsInsecureHTTPLoads</key><true/>\n                \
             <key>NSIncludesSubdomains</key><false/>\n            </dict>\n        </dict>",
            h = xml_escape(host)
        ));
    }
    out.push_str("\n    </dict>");
    out
}

/// The Android `<application>` cleartext attribute and, for a plain-http
/// remote host, the `res/xml/network_security_config.xml` that permits
/// cleartext for exactly that host. The development default (the emulator's
/// host alias, or another local host over http) keeps the global
/// `usesCleartextTraffic` flag; an https address permits no cleartext.
pub fn android_cleartext(u: &AppUrl) -> (String, Option<String>) {
    if let Some(host) = u.cleartext_host() {
        let cfg = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <!-- Generated by `sky build`: the backend address is plain http\n     \
             (App.withAppUrl / SKY_APP_URL), so cleartext is permitted for exactly\n     \
             that host. Every other host needs https. -->\n\
             <network-security-config>\n    \
             <domain-config cleartextTrafficPermitted=\"true\">\n        \
             <domain includeSubdomains=\"false\">{}</domain>\n    \
             </domain-config>\n\
             </network-security-config>\n",
            xml_escape(host)
        );
        (
            "\n        android:networkSecurityConfig=\"@xml/network_security_config\"".to_string(),
            Some(cfg),
        )
    } else if u.scheme == "http" {
        (
            "\n        android:usesCleartextTraffic=\"true\"".to_string(),
            None,
        )
    } else {
        (String::new(), None)
    }
}

/// The Sky expression the desktop shell uses as its built-in address: the
/// set URL as a literal, or — for the default — the loopback address on the
/// `PORT` read at run time (the build-time `PORT`, else 8951, as its default).
pub fn desktop_url_expr(u: &AppUrl) -> String {
    match &u.source {
        Source::Default { port } => format!(
            "\"http://{}:\" ++ System.getenvOr \"PORT\" \"{port}\" ++ \"/\"",
            Shell::Desktop.default_host()
        ),
        _ => sky_string_literal(&u.url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(shell: Shell, env: Option<&str>, builder: Option<&str>, port: Option<&str>) -> AppUrl {
        resolve(shell, env, builder, port).unwrap_or_else(|e| panic!("resolve failed: {e}"))
    }

    // ---- resolution order: SKY_APP_URL > App.withAppUrl > default ----

    #[test]
    fn env_overrides_the_builder() {
        let u = ok(
            Shell::Ios,
            Some("https://env.example.test/"),
            Some("https://builder.example.test/"),
            None,
        );
        assert_eq!(u.url, "https://env.example.test/");
        assert_eq!(u.source, Source::Env);
        assert!(u.summary().contains("(SKY_APP_URL)"), "{}", u.summary());
    }

    #[test]
    fn the_builder_is_used_when_env_is_unset() {
        let u = ok(
            Shell::Android,
            None,
            Some("https://example.test/"),
            Some("8000"),
        );
        assert_eq!(u.url, "https://example.test/");
        assert_eq!(u.source, Source::Builder);
        assert_eq!(u.summary(), "loads https://example.test/ (App.withAppUrl)");
    }

    #[test]
    fn the_default_follows_port_per_shell() {
        let ios = ok(Shell::Ios, None, None, Some("8000"));
        assert_eq!(ios.url, "http://localhost:8000/");
        assert_eq!(ios.source, Source::Default { port: 8000 });
        assert!(
            ios.summary().contains("(default, PORT=8000)"),
            "{}",
            ios.summary()
        );
        let android = ok(Shell::Android, None, None, Some("8000"));
        assert_eq!(android.url, "http://10.0.2.2:8000/");
        let desktop = ok(Shell::Desktop, None, None, Some("8000"));
        assert_eq!(desktop.url, "http://127.0.0.1:8000/");
    }

    #[test]
    fn a_missing_or_bad_port_falls_back_to_8951() {
        assert_eq!(parse_port(None), 8951);
        assert_eq!(parse_port(Some("")), 8951);
        assert_eq!(parse_port(Some("abc")), 8951);
        assert_eq!(parse_port(Some("0")), 8951);
        assert_eq!(parse_port(Some(" 9000 ")), 9000);
        assert_eq!(
            ok(Shell::Ios, None, None, None).url,
            "http://localhost:8951/"
        );
        assert_eq!(
            ok(Shell::Android, None, None, None).url,
            "http://10.0.2.2:8951/"
        );
    }

    // ---- validation ----

    #[test]
    fn non_http_urls_are_refused_naming_the_source() {
        for bad in [
            "ftp://x",
            "not a url",
            "",
            "   ",
            "http://",
            "https:///path",
            "example.test",
        ] {
            let e = resolve(Shell::Ios, None, Some(bad), None).unwrap_err();
            assert!(e.contains("App.withAppUrl"), "builder {bad:?}: {e}");
            let e = resolve(Shell::Ios, Some(bad), None, None).unwrap_err();
            assert!(e.contains("SKY_APP_URL"), "env {bad:?}: {e}");
        }
    }

    #[test]
    fn malformed_authorities_are_refused() {
        for bad in [
            "https://user:pw@example.test/",
            "https://example.test:99999/",
            "https://example.test:abc/",
            "https://exa mple.test/",
            "https://example.test/\"quote",
            "https://example.test/a\\b",
            "https://[::1/",
        ] {
            assert!(
                resolve(Shell::Android, None, Some(bad), None).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn a_missing_trailing_slash_is_normalised() {
        let cases = [
            ("https://example.test", "https://example.test/"),
            ("https://example.test/app", "https://example.test/app/"),
            ("https://example.test/app/", "https://example.test/app/"),
            ("HTTPS://Example.TEST:8443", "https://example.test:8443/"),
            ("https://example.test?x=1", "https://example.test/?x=1"),
            ("https://example.test/p?x=1", "https://example.test/p?x=1"),
            ("  https://example.test/  ", "https://example.test/"),
        ];
        for (raw, want) in cases {
            assert_eq!(ok(Shell::Ios, None, Some(raw), None).url, want, "{raw}");
        }
    }

    // ---- cleartext exception host ----

    #[test]
    fn plain_http_to_a_remote_host_needs_an_exception_for_exactly_that_host() {
        let u = ok(Shell::Ios, None, Some("http://Example.test:8000/app"), None);
        assert_eq!(u.host, "example.test");
        assert_eq!(u.cleartext_host(), Some("example.test"));
        assert!(u.cleartext_warning().unwrap().contains("https"));
    }

    #[test]
    fn https_and_local_hosts_need_no_exception() {
        for raw in [
            "https://example.test/",
            "http://localhost:8000/",
            "http://127.0.0.1:8000/",
            "http://10.0.2.2:8000/",
            "http://[::1]:8000/",
        ] {
            let u = ok(Shell::Android, None, Some(raw), None);
            assert_eq!(u.cleartext_host(), None, "{raw}");
            assert_eq!(u.cleartext_warning(), None, "{raw}");
        }
        assert_eq!(ok(Shell::Android, None, None, None).cleartext_host(), None);
    }

    // ---- escaping ----

    #[test]
    fn string_literals_escape_for_swift_and_java() {
        assert_eq!(swift_string_literal("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(swift_string_literal("\\(x)"), "\"\\\\(x)\"");
        assert_eq!(java_string_literal("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(java_string_literal("\u{1}"), "\"\\u0001\"");
    }

    // ---- platform configuration ----

    #[test]
    fn ios_plist_adds_an_exception_domain_only_for_a_cleartext_host() {
        let remote = ok(Shell::Ios, None, Some("http://example.test/"), None);
        let plist = ios_ats_plist(&remote);
        assert!(plist.contains("<key>NSExceptionDomains</key>"), "{plist}");
        assert!(plist.contains("<key>example.test</key>"), "{plist}");
        assert!(
            plist.contains("<key>NSExceptionAllowsInsecureHTTPLoads</key><true/>"),
            "{plist}"
        );
        assert!(!plist.contains("NSAllowsArbitraryLoads"), "{plist}");
        let local = ios_ats_plist(&ok(Shell::Ios, None, None, None));
        assert!(local.contains("NSAllowsLocalNetworking"), "{local}");
        assert!(!local.contains("NSExceptionDomains"), "{local}");
    }

    #[test]
    fn android_scopes_cleartext_to_the_one_host() {
        let remote = ok(
            Shell::Android,
            None,
            Some("http://example.test:8000/"),
            None,
        );
        let (attr, cfg) = android_cleartext(&remote);
        assert!(
            attr.contains("android:networkSecurityConfig=\"@xml/network_security_config\""),
            "{attr}"
        );
        assert!(!attr.contains("usesCleartextTraffic"), "{attr}");
        let cfg = cfg.expect("a network security config");
        assert!(cfg.contains("cleartextTrafficPermitted=\"true\""), "{cfg}");
        assert!(cfg.contains(">example.test</domain>"), "{cfg}");

        // Default (emulator host): today's global cleartext flag, no config file.
        let (attr, cfg) = android_cleartext(&ok(Shell::Android, None, None, None));
        assert!(
            attr.contains("android:usesCleartextTraffic=\"true\""),
            "{attr}"
        );
        assert!(cfg.is_none());

        // https: no cleartext at all.
        let (attr, cfg) = android_cleartext(&ok(
            Shell::Android,
            None,
            Some("https://example.test/"),
            None,
        ));
        assert!(
            !attr.contains("Cleartext") && !attr.contains("networkSecurityConfig"),
            "{attr}"
        );
        assert!(cfg.is_none());
    }

    #[test]
    fn desktop_bakes_a_set_url_and_keeps_the_run_time_port_default() {
        let set = desktop_url_expr(&ok(
            Shell::Desktop,
            None,
            Some("https://example.test/"),
            None,
        ));
        assert_eq!(set, "\"https://example.test/\"");
        let default = desktop_url_expr(&ok(Shell::Desktop, None, None, Some("8000")));
        assert!(
            default.contains("System.getenvOr \"PORT\" \"8000\""),
            "{default}"
        );
        assert!(default.contains("127.0.0.1"), "{default}");
    }

    #[test]
    fn frontend_shell_names_map_to_shells() {
        assert_eq!(Shell::from_frontend_shell("ios"), Some(Shell::Ios));
        assert_eq!(Shell::from_frontend_shell("android"), Some(Shell::Android));
        assert_eq!(Shell::from_frontend_shell("desktop"), Some(Shell::Desktop));
        assert_eq!(Shell::from_frontend_shell("web"), None);
        assert_eq!(Shell::from_frontend_shell("tablet"), None);
    }

    // ---- App.withBundledClient: the client inside the app ----

    #[test]
    fn a_bundled_client_loads_a_private_in_app_origin_per_shell() {
        let ios = ok(Shell::Ios, None, Some(BUNDLED_SENTINEL), Some("8000"));
        assert_eq!(ios.url, "sky-app://app/");
        assert_eq!(ios.source, Source::Bundled);
        assert!(ios.is_bundled());
        let android = ok(Shell::Android, None, Some(BUNDLED_SENTINEL), None);
        assert_eq!(android.url, "https://appassets.androidplatform.net/");
        assert_eq!(android.scheme, "https");
        let desktop = ok(Shell::Desktop, None, Some(BUNDLED_SENTINEL), None);
        assert!(desktop.is_bundled());
        for u in [&ios, &android, &desktop] {
            assert!(
                u.summary().contains("App.withBundledClient"),
                "{}",
                u.summary()
            );
            assert!(u.summary().contains("no backend"), "{}", u.summary());
            // No cleartext exception, and a release accepts it: nothing is
            // loaded over the network.
            assert_eq!(u.cleartext_host(), None);
            assert_eq!(u.release_unreachable_reason(), None);
        }
        let (attr, cfg) = android_cleartext(&android);
        assert!(attr.is_empty() && cfg.is_none(), "{attr}");
    }

    #[test]
    fn a_bundled_client_refuses_sky_app_url_naming_both() {
        let e = resolve(
            Shell::Ios,
            Some("https://example.test/"),
            Some(BUNDLED_SENTINEL),
            None,
        )
        .unwrap_err();
        assert!(
            e.contains("App.withBundledClient") && e.contains("SKY_APP_URL"),
            "{e}"
        );
    }

    #[test]
    fn the_bundled_sentinel_is_not_a_url_the_builder_accepts() {
        // The builder value goes through `validate`, which needs http(s).
        let e = validate(BUNDLED_SENTINEL, Source::Builder, Shell::Ios).unwrap_err();
        assert!(e.contains("App.withAppUrl"), "{e}");
    }
}
