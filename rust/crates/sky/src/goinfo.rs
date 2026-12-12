//! The Go build information a Go binary carries (#399).
//!
//! Every Go binary since Go 1.18 holds the module list the linker used: the
//! main module, each dependency with its version and `go.sum` hash, each
//! replacement, the build settings and the Go release. `go version -m` prints
//! it. This module reads the same record from the bytes, with no `go` on
//! PATH, so the SBOM lists exactly the modules the build linked.
//!
//! The record starts with the 14-byte magic `\xff Go buildinf:` in a 32-byte
//! header. Byte 14 is the pointer size and byte 15 the flags; flag bit 2 says
//! the two strings follow the header inline, each with a uvarint length: the
//! Go version, then the module text. The module text is wrapped in two 16-byte
//! sentinels, which are removed here as `debug/buildinfo` removes them.
//!
//! `parse_go_version_m` reads the text `go version -m` prints. The SBOM tests
//! compare the two: a module the generator leaves out fails the completeness
//! check (`sbom::completeness_gaps`).

/// One module line: `mod`, `dep` or a `=>` replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModRef {
    pub path: String,
    pub version: String,
    /// The `go.sum` hash (`h1:…`), when the line has one.
    pub sum: Option<String>,
    /// The module that replaced this one (`=>` line), if any.
    pub replaced_by: Option<Box<ModRef>>,
}

/// The build information of one Go binary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildInfo {
    /// `go1.27.4`.
    pub go_version: String,
    /// The main package path (`sky-app`).
    pub path: String,
    pub main: Option<ModRef>,
    pub deps: Vec<ModRef>,
    /// `build` lines, in order (`GOOS=js`, `-trimpath=true`, …).
    pub settings: Vec<(String, String)>,
}

impl BuildInfo {
    /// The value of one build setting.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

const MAGIC: &[u8] = b"\xff Go buildinf:";
const HEADER: usize = 32;
const FLAG_INLINE: u8 = 0x2;

fn uvarint(b: &[u8]) -> Option<(u64, usize)> {
    let mut x: u64 = 0;
    let mut s = 0u32;
    for (i, &c) in b.iter().enumerate().take(10) {
        if c < 0x80 {
            return Some((x | (u64::from(c) << s), i + 1));
        }
        x |= u64::from(c & 0x7f) << s;
        s += 7;
    }
    None
}

fn read_str(b: &[u8]) -> Option<(&[u8], usize)> {
    let (n, k) = uvarint(b)?;
    let n = usize::try_from(n).ok()?;
    let end = k.checked_add(n)?;
    Some((b.get(k..end)?, end))
}

/// Read the build information from the bytes of a Go binary (ELF, Mach-O, PE
/// or wasm). `Err` names why there is none.
pub fn read_buildinfo(bytes: &[u8]) -> Result<BuildInfo, String> {
    let mut from = 0usize;
    while let Some(off) = find(&bytes[from..], MAGIC).map(|o| o + from) {
        from = off + 1;
        // The header is 16-byte aligned in the data section.
        if off % 16 != 0 || off + HEADER > bytes.len() {
            continue;
        }
        let flags = bytes[off + 15];
        if flags & FLAG_INLINE == 0 {
            return Err(
                "the binary was built by a Go release older than 1.18 (no inline build information)"
                    .into(),
            );
        }
        let rest = &bytes[off + HEADER..];
        let Some((ver, k)) = read_str(rest) else {
            continue;
        };
        let Some((modinfo, _)) = read_str(&rest[k..]) else {
            continue;
        };
        let go_version = String::from_utf8_lossy(ver).to_string();
        // Strip the 16-byte sentinels around the module text.
        let mut text = modinfo;
        if text.len() >= 33 && text[text.len() - 17] == b'\n' {
            text = &text[16..text.len() - 16];
        }
        let mut info = parse_modinfo(&String::from_utf8_lossy(text));
        info.go_version = go_version;
        return Ok(info);
    }
    Err("no Go build information in the file (not a Go binary)".into())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn mod_ref(fields: &[&str]) -> Option<ModRef> {
    let path = fields.first()?.to_string();
    Some(ModRef {
        path,
        version: fields.get(1).map(|s| s.to_string()).unwrap_or_default(),
        sum: fields
            .get(2)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        replaced_by: None,
    })
}

/// Read the module text of a build information record (`path`, `mod`, `dep`,
/// `=>`, `build` lines, tab separated). `go version -m` prints the same lines
/// with one leading tab, and this accepts that form too.
pub fn parse_modinfo(text: &str) -> BuildInfo {
    let mut info = BuildInfo::default();
    for raw in text.lines() {
        let line = raw.strip_prefix('\t').unwrap_or(raw);
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.first().copied() {
            Some("path") => info.path = fields.get(1).unwrap_or(&"").to_string(),
            Some("mod") => info.main = mod_ref(&fields[1..]),
            Some("dep") => {
                if let Some(m) = mod_ref(&fields[1..]) {
                    info.deps.push(m);
                }
            }
            Some("=>") => {
                let r = mod_ref(&fields[1..]).map(Box::new);
                if let Some(last) = info.deps.last_mut() {
                    last.replaced_by = r;
                } else if let Some(m) = info.main.as_mut() {
                    m.replaced_by = r;
                }
            }
            Some("build") => {
                if let Some((k, v)) = fields.get(1).and_then(|kv| kv.split_once('=')) {
                    info.settings.push((k.to_string(), v.to_string()));
                }
            }
            _ => {}
        }
    }
    info
}

/// The `(path, version)` of each `dep` line `go version -m <binary>` printed.
/// The first line (`<file>: go1.x`) and the `path` / `mod` / `build` lines
/// are not dependencies.
pub fn parse_go_version_m(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = parse_modinfo(text)
        .deps
        .into_iter()
        .map(|d| (d.path, d.version))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const MODINFO: &str = "path\tsky-app\nmod\tsky-app\t(devel)\t\n\
dep\tgithub.com/google/uuid\tv1.6.0\th1:NIvaJDMOsjHA8n1jAhLSgzrAzy1Hgr+hNrb57e+94F0=\n\
dep\texample.com/old\tv1.0.0\n=>\t../local\t(devel)\t\n\
build\t-trimpath=true\nbuild\tGOOS=js\n";

    /// A minimal binary: some bytes, then an aligned header with the inline
    /// flag, the Go version and the sentinel-wrapped module text.
    pub(crate) fn fake_binary(go: &str, modinfo: &str) -> Vec<u8> {
        let mut b = vec![0u8; 48];
        let mut h = MAGIC.to_vec();
        h.push(8);
        h.push(FLAG_INLINE);
        h.resize(HEADER, 0);
        b.extend(h);
        b.push(go.len() as u8);
        b.extend(go.as_bytes());
        let mut wrapped = vec![b'S'; 16];
        wrapped.extend(modinfo.as_bytes());
        wrapped.extend(vec![b'S'; 16]);
        // Two-byte uvarint length.
        let n = wrapped.len();
        b.push((n as u8 & 0x7f) | 0x80);
        b.push((n >> 7) as u8);
        b.extend(wrapped);
        b.extend(vec![0u8; 20]);
        b
    }

    #[test]
    fn reads_inline_build_information() {
        let bin = fake_binary("go1.27.4", MODINFO);
        let info = read_buildinfo(&bin).expect("buildinfo");
        assert_eq!(info.go_version, "go1.27.4");
        assert_eq!(info.path, "sky-app");
        assert_eq!(info.main.as_ref().unwrap().version, "(devel)");
        assert_eq!(info.deps.len(), 2);
        assert_eq!(info.deps[0].path, "github.com/google/uuid");
        assert_eq!(
            info.deps[0].sum.as_deref(),
            Some("h1:NIvaJDMOsjHA8n1jAhLSgzrAzy1Hgr+hNrb57e+94F0=")
        );
        assert_eq!(
            info.deps[1].replaced_by.as_ref().unwrap().path,
            "../local".to_string()
        );
        assert_eq!(info.setting("GOOS"), Some("js"));
    }

    #[test]
    fn a_file_with_no_record_is_refused() {
        assert!(read_buildinfo(b"plain bytes, not a binary").is_err());
    }

    #[test]
    fn go_version_m_text_is_read_as_the_same_modules() {
        let printed = format!(
            "sky-out/app: go1.27.4\n{}",
            MODINFO
                .lines()
                .map(|l| format!("\t{l}\n"))
                .collect::<String>()
        );
        assert_eq!(
            parse_go_version_m(&printed),
            vec![
                ("example.com/old".to_string(), "v1.0.0".to_string()),
                ("github.com/google/uuid".to_string(), "v1.6.0".to_string()),
            ]
        );
    }
}
