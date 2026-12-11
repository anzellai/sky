//! The Sigstore signature check of a Sky release (#408, #409).
//!
//! The release workflow signs every asset with cosign keyless signing: the
//! workflow's GitHub OIDC token gets a 10-minute certificate from Fulcio, the
//! signature is written to the Rekor transparency log, and the result is a
//! Sigstore bundle (`<asset>.sigstore.json`, bundle v0.3) published next to
//! the asset. `sky upgrade` checks the bundle of `checksums.txt` before it
//! reads the checksums, so an archive is installed only when
//!
//! 1. its SHA-256 is the one `checksums.txt` lists, and
//! 2. `checksums.txt` carries a signature that only a run of
//!    `anzellai/sky/.github/workflows/release.yml` on the tag being installed
//!    could have made.
//!
//! A changed release (new archive and a `checksums.txt` that matches it) fails
//! step 2: whoever changed it would need a Fulcio certificate for that
//! workflow identity, which Fulcio issues only for an OIDC token GitHub signs
//! for a run of that workflow.
//!
//! What is checked, all offline against the pinned trust root below:
//!
//! - the signing certificate chains to the pinned Fulcio intermediate and root
//!   (ECDSA P-384), was valid at the time Rekor recorded the entry, is not a
//!   CA, allows digital signatures and has the code-signing extended key
//!   usage;
//! - the certificate names the expected signer: the URI subject alternative
//!   name is exactly the workflow at the tag, the OIDC issuer extension is
//!   GitHub Actions, and (when present) the source repository and source ref
//!   extensions are this repository and the tag;
//! - the signature (ECDSA P-256) is over the file's bytes, and the bundle's
//!   digest is the file's SHA-256;
//! - the Rekor entry is a `hashedrekord` that records this digest, this
//!   signature and this certificate, its signed entry timestamp verifies
//!   with the pinned Rekor key, and its inclusion proof (when present) leads
//!   to the root of a checkpoint signed by the same key.
//!
//! What is not checked: the embedded certificate transparency SCT, and the
//! RFC 3161 timestamps (the Rekor time is the one used). `cosign
//! verify-blob` checks both; the release workflow runs it on every asset.
//!
//! Why this module and not a crate: the `sigstore` crate (Apache-2.0) pulls an
//! async HTTP client, a TLS stack and a TUF client into the compiler for what
//! is one offline check of one file format. The parts used here are
//! RustCrypto's `p256`, `p384`, `sha2` and `x509-cert` (Apache-2.0 OR MIT).
//!
//! The trust root is pinned in the binary (`src/sigstore/`), copied from
//! `targets/trusted_root.json` of github.com/sigstore/root-signing: the Fulcio
//! certificate authority valid from 2022-04-13 and the Rekor v1 log key valid
//! from 2021-01-12. A rotation of either needs a Sky release that carries the
//! new key, before the old one stops signing. The Fulcio root expires on
//! 2031-10-05. `install.sh` carries the same three files
//! (`install_sh_pins_the_same_trust_root` keeps them equal).

use base64::Engine as _;
use sha2::{Digest, Sha256};
use x509_cert::der::Decode;

/// One Fulcio certificate authority: the intermediate that issues leaf
/// certificates and the root that issued it, with the window (Unix seconds)
/// in which it issued.
pub struct FulcioCa {
    pub intermediate_der: Vec<u8>,
    pub root_der: Vec<u8>,
    pub valid_from: u64,
    pub valid_until: Option<u64>,
}

/// One Rekor transparency log key (ECDSA P-256, SubjectPublicKeyInfo DER).
/// Its log id is the SHA-256 of that DER.
pub struct RekorKey {
    pub spki_der: Vec<u8>,
    pub valid_from: u64,
    pub valid_until: Option<u64>,
}

/// The keys a bundle must chain to.
pub struct TrustRoot {
    pub fulcio: Vec<FulcioCa>,
    pub rekor: Vec<RekorKey>,
}

/// Who must have signed: the certificate identity (the URI subject
/// alternative name), the OIDC issuer, and the source repository and ref
/// Fulcio records for a GitHub Actions token.
pub struct Signer {
    pub identity: String,
    pub issuer: String,
    pub source_repository: Option<String>,
    pub source_ref: Option<String>,
}

/// What a passed check found.
#[derive(Debug)]
pub struct Verified {
    /// When Rekor recorded the signature (Unix seconds).
    pub integrated_time: u64,
    /// The entry's index in the Rekor log.
    pub log_index: u64,
}

/// The OIDC issuer of a GitHub Actions token.
pub const GITHUB_ACTIONS_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// The repository whose release workflow signs Sky releases.
pub const RELEASE_REPOSITORY: &str = "https://github.com/anzellai/sky";

/// The signer of the Sky release `tag` (`v0.34.0`): the release workflow of
/// this repository, run for that tag.
pub fn release_signer(tag: &str) -> Signer {
    let git_ref = format!("refs/tags/{tag}");
    Signer {
        identity: format!("{RELEASE_REPOSITORY}/.github/workflows/release.yml@{git_ref}"),
        issuer: GITHUB_ACTIONS_ISSUER.to_string(),
        source_repository: Some(RELEASE_REPOSITORY.to_string()),
        source_ref: Some(git_ref),
    }
}

/// The pinned Fulcio root (`O=sigstore.dev, CN=sigstore`).
pub const FULCIO_ROOT_PEM: &str = include_str!("sigstore/fulcio_root.pem");
/// The pinned Fulcio intermediate (`O=sigstore.dev, CN=sigstore-intermediate`).
pub const FULCIO_INTERMEDIATE_PEM: &str = include_str!("sigstore/fulcio_intermediate.pem");
/// The pinned Rekor v1 log key (`rekor.sigstore.dev`).
pub const REKOR_PEM: &str = include_str!("sigstore/rekor.pem");

/// The Sigstore public-good trust root, as pinned in the binary.
pub fn public_good() -> TrustRoot {
    TrustRoot {
        fulcio: vec![FulcioCa {
            intermediate_der: pem_to_der(FULCIO_INTERMEDIATE_PEM).expect("pinned PEM"),
            root_der: pem_to_der(FULCIO_ROOT_PEM).expect("pinned PEM"),
            // 2022-04-13T20:06:15Z, open-ended (trusted_root.json).
            valid_from: 1_649_880_375,
            valid_until: None,
        }],
        rekor: vec![RekorKey {
            spki_der: pem_to_der(REKOR_PEM).expect("pinned PEM"),
            // 2021-01-12T11:53:27Z, open-ended.
            valid_from: 1_610_452_407,
            valid_until: None,
        }],
    }
}

/// The DER inside the first PEM block of `pem`.
pub fn pem_to_der(pem: &str) -> Result<Vec<u8>, String> {
    let mut inside = false;
    let mut b64 = String::new();
    for line in pem.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN ") {
            inside = true;
        } else if line.starts_with("-----END ") {
            if inside {
                return b64d(&b64);
            }
        } else if inside {
            b64.push_str(line);
        }
    }
    Err("no PEM block".to_string())
}

fn b64d(s: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .map_err(|e| format!("bad base64 ({e})"))
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A JSON field that protobuf JSON writes as a string or a number (int64).
fn json_u64(v: &serde_json::Value) -> Option<u64> {
    match v {
        serde_json::Value::String(s) => s.parse().ok(),
        serde_json::Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

fn field<'a>(v: &'a serde_json::Value, path: &[&str]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(v, |v, k| v.get(*k))
}

fn str_field(v: &serde_json::Value, path: &[&str]) -> Result<String, String> {
    field(v, path)
        .and_then(|x| x.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("the bundle has no `{}`", path.join(".")))
}

// ---- DER ----------------------------------------------------------------

/// One DER element: its tag, the whole element and its content.
struct Tlv<'a> {
    tag: u8,
    whole: &'a [u8],
    content: &'a [u8],
}

/// Read the DER element at the start of `input`, and the rest after it.
fn tlv(input: &[u8]) -> Result<(Tlv<'_>, &[u8]), String> {
    let bad = || "malformed DER".to_string();
    let tag = *input.first().ok_or_else(bad)?;
    if tag & 0x1f == 0x1f {
        return Err("multi-byte DER tags are not used here".to_string());
    }
    let first = *input.get(1).ok_or_else(bad)?;
    let (len, hdr) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 {
            return Err(bad());
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *input.get(2 + i).ok_or_else(bad)? as usize;
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len).ok_or_else(bad)?;
    if end > input.len() {
        return Err(bad());
    }
    Ok((
        Tlv {
            tag,
            whole: &input[..end],
            content: &input[hdr..end],
        },
        &input[end..],
    ))
}

/// The elements inside a constructed DER element's content.
fn children(content: &[u8]) -> Result<Vec<Tlv<'_>>, String> {
    let mut out = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let (t, r) = tlv(rest)?;
        out.push(t);
        rest = r;
    }
    Ok(out)
}

/// The to-be-signed bytes of a certificate, exactly as they were signed.
fn tbs_bytes(cert_der: &[u8]) -> Result<&[u8], String> {
    let (outer, _) = tlv(cert_der)?;
    let (tbs, _) = tlv(outer.content)?;
    Ok(tbs.whole)
}

const OID_ECDSA_SHA384: &str = "1.2.840.10045.4.3.3";
const OID_EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
const OID_P256: &str = "1.2.840.10045.3.1.7";
const OID_P384: &str = "1.3.132.0.34";
const OID_KEY_USAGE: &str = "2.5.29.15";
const OID_EXT_KEY_USAGE: &str = "2.5.29.37";
const OID_SUBJECT_ALT_NAME: &str = "2.5.29.17";
const OID_BASIC_CONSTRAINTS: &str = "2.5.29.19";
/// Fulcio's OIDC issuer extension, raw bytes (deprecated, still issued).
const OID_FULCIO_ISSUER_V1: &str = "1.3.6.1.4.1.57264.1.1";
/// Fulcio's OIDC issuer extension, a DER UTF8String.
const OID_FULCIO_ISSUER_V2: &str = "1.3.6.1.4.1.57264.1.8";
const OID_FULCIO_SOURCE_REPO: &str = "1.3.6.1.4.1.57264.1.12";
const OID_FULCIO_SOURCE_REF: &str = "1.3.6.1.4.1.57264.1.14";
/// id-kp-codeSigning (1.3.6.1.5.5.7.3.3), as a DER OBJECT IDENTIFIER.
const DER_CODE_SIGNING: &[u8] = &[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03];

type Cert = x509_cert::Certificate;

fn parse_cert(der: &[u8], what: &str) -> Result<Cert, String> {
    Cert::from_der(der).map_err(|e| format!("the {what} certificate does not parse ({e})"))
}

/// The curve of an EC public key and its SEC1 point.
fn ec_key(cert: &Cert) -> Result<(String, Vec<u8>), String> {
    let spki = &cert.tbs_certificate().subject_public_key_info();
    if spki.algorithm.oid.to_string() != OID_EC_PUBLIC_KEY {
        return Err("the certificate key is not an EC key".to_string());
    }
    let curve = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|p| p.decode_as::<x509_cert::der::asn1::ObjectIdentifier>().ok())
        .map(|o| o.to_string())
        .ok_or_else(|| "the certificate key names no curve".to_string())?;
    Ok((curve, spki.subject_public_key.raw_bytes().to_vec()))
}

/// Check that `issuer` (a P-384 CA key) signed `cert_der` with ECDSA SHA-384.
fn check_issued_by(cert_der: &[u8], cert: &Cert, issuer: &Cert) -> Result<(), String> {
    use p384::ecdsa::signature::Verifier as _;
    if cert.signature_algorithm().oid.to_string() != OID_ECDSA_SHA384 {
        return Err("the certificate is not signed with ECDSA SHA-384".to_string());
    }
    if cert.tbs_certificate().issuer() != issuer.tbs_certificate().subject() {
        return Err("the certificate was not issued by the pinned Fulcio CA".to_string());
    }
    let (curve, point) = ec_key(issuer)?;
    if curve != OID_P384 {
        return Err("the Fulcio CA key is not P-384".to_string());
    }
    let key = p384::ecdsa::VerifyingKey::from_sec1_bytes(&point)
        .map_err(|_| "the Fulcio CA key does not parse".to_string())?;
    let sig = p384::ecdsa::Signature::from_der(cert.signature().raw_bytes())
        .map_err(|_| "the certificate signature does not parse".to_string())?;
    key.verify(tbs_bytes(cert_der)?, &sig).map_err(|_| {
        "the certificate signature does not verify against the pinned Fulcio CA".to_string()
    })
}

/// Verify an ECDSA P-256 SHA-256 signature by a SubjectPublicKeyInfo DER key.
fn p256_verify(spki_der: &[u8], msg: &[u8], sig_der: &[u8]) -> bool {
    use p256::ecdsa::signature::Verifier as _;
    use x509_cert::spki::SubjectPublicKeyInfoRef;
    let Ok(spki) = SubjectPublicKeyInfoRef::from_der(spki_der) else {
        return false;
    };
    let Ok(key) = p256::ecdsa::VerifyingKey::from_sec1_bytes(spki.subject_public_key.raw_bytes())
    else {
        return false;
    };
    let Ok(sig) = p256::ecdsa::Signature::from_der(sig_der) else {
        return false;
    };
    key.verify(msg, &sig).is_ok()
}

fn extension<'a>(cert: &'a Cert, oid: &str) -> Option<&'a x509_cert::ext::Extension> {
    cert.tbs_certificate()
        .extensions()?
        .iter()
        .find(|e| e.extn_id.to_string() == oid)
}

/// A Fulcio string extension: the v1 form is the raw bytes, the v2 form a DER
/// UTF8String.
fn fulcio_string(cert: &Cert, oid: &str, der_string: bool) -> Result<Option<String>, String> {
    let Some(ext) = extension(cert, oid) else {
        return Ok(None);
    };
    let bytes = ext.extn_value.as_bytes();
    let bytes = if der_string {
        let (t, _) = tlv(bytes)?;
        if t.tag != 0x0c {
            return Err(format!(
                "the certificate extension {oid} is not a UTF8String"
            ));
        }
        t.content
    } else {
        bytes
    };
    String::from_utf8(bytes.to_vec())
        .map(Some)
        .map_err(|_| format!("the certificate extension {oid} is not UTF-8"))
}

/// The URI subject alternative names of `cert`.
fn san_uris(cert: &Cert) -> Result<Vec<String>, String> {
    let Some(ext) = extension(cert, OID_SUBJECT_ALT_NAME) else {
        return Ok(Vec::new());
    };
    let (seq, _) = tlv(ext.extn_value.as_bytes())?;
    Ok(children(seq.content)?
        .into_iter()
        // uniformResourceIdentifier [6] IMPLICIT IA5String
        .filter(|n| n.tag == 0x86)
        .map(|n| String::from_utf8_lossy(n.content).into_owned())
        .collect())
}

/// The leaf checks that do not depend on the signer: not a CA, a digital
/// signature key, code signing.
fn check_leaf_usage(cert: &Cert) -> Result<(), String> {
    if let Some(bc) = extension(cert, OID_BASIC_CONSTRAINTS) {
        let (seq, _) = tlv(bc.extn_value.as_bytes())?;
        if children(seq.content)?
            .first()
            .is_some_and(|c| c.tag == 0x01 && c.content.first().is_some_and(|b| *b != 0))
        {
            return Err("the signing certificate is a CA certificate".to_string());
        }
    }
    let ku = extension(cert, OID_KEY_USAGE)
        .ok_or_else(|| "the signing certificate has no key usage".to_string())?;
    let (bits, _) = tlv(ku.extn_value.as_bytes())?;
    // BIT STRING: unused-bits byte, then digitalSignature is the top bit.
    if bits.tag != 0x03 || bits.content.get(1).is_none_or(|b| b & 0x80 == 0) {
        return Err("the signing certificate does not allow digital signatures".to_string());
    }
    let eku = extension(cert, OID_EXT_KEY_USAGE)
        .ok_or_else(|| "the signing certificate has no extended key usage".to_string())?;
    let (seq, _) = tlv(eku.extn_value.as_bytes())?;
    if !children(seq.content)?
        .iter()
        .any(|c| c.whole == DER_CODE_SIGNING)
    {
        return Err("the signing certificate is not for code signing".to_string());
    }
    Ok(())
}

/// Check that `cert` names `signer`.
fn check_signer(cert: &Cert, signer: &Signer) -> Result<(), String> {
    let uris = san_uris(cert)?;
    if !uris.iter().any(|u| *u == signer.identity) {
        return Err(format!(
            "the signature is not from the expected signer.\n  expected: {}\n  found:    {}",
            signer.identity,
            if uris.is_empty() {
                "(no URI identity: not a GitHub Actions signature)".to_string()
            } else {
                uris.join(", ")
            }
        ));
    }
    let issuer = match fulcio_string(cert, OID_FULCIO_ISSUER_V2, true)? {
        Some(i) => i,
        None => fulcio_string(cert, OID_FULCIO_ISSUER_V1, false)?
            .ok_or_else(|| "the signing certificate names no OIDC issuer".to_string())?,
    };
    if issuer != signer.issuer {
        return Err(format!(
            "the signature's OIDC issuer is {issuer}, expected {}",
            signer.issuer
        ));
    }
    for (oid, want, what) in [
        (
            OID_FULCIO_SOURCE_REPO,
            &signer.source_repository,
            "source repository",
        ),
        (OID_FULCIO_SOURCE_REF, &signer.source_ref, "source ref"),
    ] {
        if let (Some(want), Some(got)) = (want, fulcio_string(cert, oid, true)?) {
            if got != *want {
                return Err(format!("the signature's {what} is {got}, expected {want}"));
            }
        }
    }
    Ok(())
}

/// Find the pinned CA that issued `leaf` and check the chain at time `t`.
fn check_chain(leaf_der: &[u8], leaf: &Cert, trust: &TrustRoot, t: u64) -> Result<(), String> {
    let mut last = "no pinned Fulcio CA".to_string();
    for ca in &trust.fulcio {
        let attempt = (|| {
            if t < ca.valid_from || ca.valid_until.is_some_and(|u| t > u) {
                return Err("the pinned Fulcio CA was not valid at the signing time".to_string());
            }
            let inter = parse_cert(&ca.intermediate_der, "Fulcio intermediate")?;
            let root = parse_cert(&ca.root_der, "Fulcio root")?;
            check_issued_by(&ca.intermediate_der, &inter, &root)?;
            check_issued_by(leaf_der, leaf, &inter)
        })();
        match attempt {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// RFC 6962 / RFC 9162 Merkle inclusion: does `leaf_hash` at `index` of a
/// tree of `size` leaves lead, through `proof`, to `root`?
fn merkle_inclusion(
    index: u64,
    size: u64,
    leaf_hash: [u8; 32],
    proof: &[[u8; 32]],
) -> Option<[u8; 32]> {
    if index >= size {
        return None;
    }
    let node = |l: &[u8; 32], r: &[u8; 32]| -> [u8; 32] {
        let mut h = Sha256::new();
        h.update([1u8]);
        h.update(l);
        h.update(r);
        h.finalize().into()
    };
    let (mut fnode, mut snode, mut r) = (index, size - 1, leaf_hash);
    for p in proof {
        if snode == 0 {
            return None;
        }
        if fnode & 1 == 1 || fnode == snode {
            r = node(p, &r);
            while fnode & 1 == 0 && fnode != 0 {
                fnode >>= 1;
                snode >>= 1;
            }
        } else {
            r = node(&r, p);
        }
        fnode >>= 1;
        snode >>= 1;
    }
    (snode == 0).then_some(r)
}

/// Check a signed checkpoint note (`origin\nsize\nroot\n…\n\n— name sig\n`)
/// against the Rekor key; return its tree size and root hash.
fn check_checkpoint(envelope: &str, key: &RekorKey) -> Result<(u64, Vec<u8>), String> {
    let split = envelope
        .find("\n\n")
        .ok_or_else(|| "the checkpoint is not a signed note".to_string())?;
    let text = &envelope[..split + 1];
    let sigs = &envelope[split + 2..];
    let log_id = sha256(&key.spki_der);
    let signed = sigs.lines().any(|line| {
        let Some(rest) = line.strip_prefix("\u{2014} ") else {
            return false;
        };
        let Some((_, b64)) = rest.rsplit_once(' ') else {
            return false;
        };
        let Ok(raw) = b64d(b64) else {
            return false;
        };
        raw.len() > 4
            && raw[..4] == log_id[..4]
            && p256_verify(&key.spki_der, text.as_bytes(), &raw[4..])
    });
    if !signed {
        return Err("the checkpoint is not signed by the pinned Rekor key".to_string());
    }
    let mut lines = text.lines();
    let _origin = lines.next();
    let size = lines
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "the checkpoint has no tree size".to_string())?;
    let root = lines
        .next()
        .ok_or_else(|| "the checkpoint has no root hash".to_string())
        .and_then(b64d)?;
    Ok((size, root))
}

/// Check the Sigstore `bundle` (JSON) of `blob` against `signer` and `trust`.
pub fn verify_blob(
    bundle: &[u8],
    blob: &[u8],
    signer: &Signer,
    trust: &TrustRoot,
) -> Result<Verified, String> {
    let b: serde_json::Value =
        serde_json::from_slice(bundle).map_err(|e| format!("the bundle is not JSON ({e})"))?;
    let media = str_field(&b, &["mediaType"])?;
    if !media.starts_with("application/vnd.dev.sigstore.bundle") {
        return Err(format!("not a Sigstore bundle (mediaType {media})"));
    }
    let vm = b
        .get("verificationMaterial")
        .ok_or_else(|| "the bundle has no verificationMaterial".to_string())?;
    let leaf_b64 = field(vm, &["certificate", "rawBytes"])
        .or_else(|| {
            field(vm, &["x509CertificateChain", "certificates"])
                .and_then(|c| c.get(0)?.get("rawBytes"))
        })
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            "the bundle has no signing certificate (a key-based signature is not accepted)"
                .to_string()
        })?;
    let leaf_der = b64d(leaf_b64)?;
    let leaf = parse_cert(&leaf_der, "signing")?;

    // The signature over the file.
    if b.get("dsseEnvelope").is_some() {
        return Err("the bundle holds an attestation, not a signature of the file".to_string());
    }
    let algo = str_field(&b, &["messageSignature", "messageDigest", "algorithm"])?;
    if algo != "SHA2_256" {
        return Err(format!("the bundle digest is {algo}, not SHA2_256"));
    }
    let digest = sha256(blob);
    if b64d(&str_field(
        &b,
        &["messageSignature", "messageDigest", "digest"],
    )?)? != digest
    {
        return Err("the bundle is for another file (its digest differs)".to_string());
    }
    let sig_b64 = str_field(&b, &["messageSignature", "signature"])?;
    let sig = b64d(&sig_b64)?;
    let (curve, point) = ec_key(&leaf)?;
    if curve != OID_P256 {
        return Err("the signing key is not P-256".to_string());
    }
    {
        use p256::ecdsa::signature::Verifier as _;
        let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(&point)
            .map_err(|_| "the signing key does not parse".to_string())?;
        let s = p256::ecdsa::Signature::from_der(&sig)
            .map_err(|_| "the signature does not parse".to_string())?;
        key.verify(blob, &s)
            .map_err(|_| "the signature does not match the file".to_string())?;
    }

    // The transparency log entry.
    let entries = vm
        .get("tlogEntries")
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "the bundle has no transparency log entry".to_string())?;
    let mut last_err = String::new();
    for entry in entries {
        match check_tlog_entry(entry, &leaf_der, &sig, &digest, trust) {
            Ok(v) => {
                if let Err(e) =
                    check_time_and_identity(&leaf_der, &leaf, signer, trust, v.integrated_time)
                {
                    return Err(e);
                }
                return Ok(v);
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn check_time_and_identity(
    leaf_der: &[u8],
    leaf: &Cert,
    signer: &Signer,
    trust: &TrustRoot,
    t: u64,
) -> Result<(), String> {
    let v = leaf.tbs_certificate().validity();
    let (nb, na) = (
        v.not_before.to_unix_duration().as_secs(),
        v.not_after.to_unix_duration().as_secs(),
    );
    if t < nb || t > na {
        return Err(format!(
            "the signing certificate was not valid when the signature was logged \
             (logged at {t}, valid {nb} to {na})"
        ));
    }
    check_chain(leaf_der, leaf, trust, t)?;
    check_leaf_usage(leaf)?;
    check_signer(leaf, signer)
}

fn check_tlog_entry(
    entry: &serde_json::Value,
    leaf_der: &[u8],
    sig: &[u8],
    digest: &[u8; 32],
    trust: &TrustRoot,
) -> Result<Verified, String> {
    let kind = str_field(entry, &["kindVersion", "kind"])?;
    let version = str_field(entry, &["kindVersion", "version"])?;
    if kind != "hashedrekord" || version != "0.0.1" {
        return Err(format!(
            "the log entry is {kind} {version}, not hashedrekord 0.0.1"
        ));
    }
    let body_b64 = str_field(entry, &["canonicalizedBody"])?;
    let body_raw = b64d(&body_b64)?;
    let body: serde_json::Value = serde_json::from_slice(&body_raw)
        .map_err(|_| "the log entry body is not JSON".to_string())?;
    if str_field(&body, &["spec", "data", "hash", "algorithm"])? != "sha256"
        || str_field(&body, &["spec", "data", "hash", "value"])? != hex(digest)
    {
        return Err("the log entry records another file".to_string());
    }
    if b64d(&str_field(&body, &["spec", "signature", "content"])?)? != sig {
        return Err("the log entry records another signature".to_string());
    }
    let logged_pem = b64d(&str_field(
        &body,
        &["spec", "signature", "publicKey", "content"],
    )?)?;
    if pem_to_der(&String::from_utf8_lossy(&logged_pem))? != leaf_der {
        return Err("the log entry records another certificate".to_string());
    }

    let log_id = b64d(&str_field(entry, &["logId", "keyId"])?)?;
    let key = trust
        .rekor
        .iter()
        .find(|k| sha256(&k.spki_der)[..] == log_id[..])
        .ok_or_else(|| "the log entry is from a log that is not pinned".to_string())?;
    let integrated_time = field(entry, &["integratedTime"])
        .and_then(json_u64)
        .ok_or_else(|| "the log entry has no integratedTime".to_string())?;
    let log_index = field(entry, &["logIndex"])
        .and_then(json_u64)
        .ok_or_else(|| "the log entry has no logIndex".to_string())?;
    if integrated_time < key.valid_from || key.valid_until.is_some_and(|u| integrated_time > u) {
        return Err("the pinned Rekor key was not valid at the logged time".to_string());
    }

    // The signed entry timestamp: Rekor's signature over the canonical JSON
    // of the entry (keys in lexical order).
    let set = b64d(&str_field(
        entry,
        &["inclusionPromise", "signedEntryTimestamp"],
    )?)?;
    let payload = format!(
        r#"{{"body":"{body_b64}","integratedTime":{integrated_time},"logID":"{}","logIndex":{log_index}}}"#,
        hex(&log_id)
    );
    if !p256_verify(&key.spki_der, payload.as_bytes(), &set) {
        return Err(
            "the log entry's signed timestamp does not verify with the pinned Rekor key"
                .to_string(),
        );
    }

    // The inclusion proof, when the bundle carries one.
    if let Some(proof) = entry.get("inclusionProof") {
        let index = field(proof, &["logIndex"])
            .and_then(json_u64)
            .ok_or_else(|| "the inclusion proof has no logIndex".to_string())?;
        let size = field(proof, &["treeSize"])
            .and_then(json_u64)
            .ok_or_else(|| "the inclusion proof has no treeSize".to_string())?;
        let root = b64d(&str_field(proof, &["rootHash"])?)?;
        let hashes = proof
            .get("hashes")
            .and_then(|h| h.as_array())
            .ok_or_else(|| "the inclusion proof has no hashes".to_string())?
            .iter()
            .map(|h| {
                h.as_str()
                    .ok_or_else(|| "bad proof hash".to_string())
                    .and_then(b64d)
                    .and_then(|v| <[u8; 32]>::try_from(v).map_err(|_| "bad proof hash".to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut leaf = Sha256::new();
        leaf.update([0u8]);
        leaf.update(&body_raw);
        let computed = merkle_inclusion(index, size, leaf.finalize().into(), &hashes)
            .ok_or_else(|| "the inclusion proof is malformed".to_string())?;
        if computed[..] != root[..] {
            return Err("the inclusion proof does not lead to its root hash".to_string());
        }
        let envelope = str_field(proof, &["checkpoint", "envelope"])?;
        let (cp_size, cp_root) = check_checkpoint(&envelope, key)?;
        if cp_size != size || cp_root != root {
            return Err("the checkpoint is for another tree".to_string());
        }
    }
    Ok(Verified {
        integrated_time,
        log_index,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn fixture(p: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/release-sig/{p}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    /// The test trust root of `tests/fixtures/release-sig/make-fixture.py`.
    pub(crate) fn test_trust() -> TrustRoot {
        let pem = |p: &str| pem_to_der(&String::from_utf8(fixture(p)).unwrap()).unwrap();
        TrustRoot {
            fulcio: vec![FulcioCa {
                intermediate_der: pem("trust/fulcio_intermediate.pem"),
                root_der: pem("trust/fulcio_root.pem"),
                valid_from: 0,
                valid_until: None,
            }],
            rekor: vec![RekorKey {
                spki_der: pem("trust/rekor.pem"),
                valid_from: 0,
                valid_until: None,
            }],
        }
    }

    fn goreleaser() -> Signer {
        Signer {
            identity: "https://github.com/goreleaser/goreleaser/.github/workflows/release.yml@refs/tags/v2.20.6".into(),
            issuer: GITHUB_ACTIONS_ISSUER.into(),
            source_repository: Some("https://github.com/goreleaser/goreleaser".into()),
            source_ref: Some("refs/tags/v2.20.6".into()),
        }
    }

    /// A real cosign bundle from GitHub Actions (goreleaser v2.20.6, made by
    /// cosign keyless signing on the public-good instance) verifies against
    /// the pinned trust root. This is the same format the release workflow
    /// writes (cosign v3, bundle v0.3, Rekor v1).
    #[test]
    fn a_real_github_actions_bundle_verifies_against_the_pinned_root() {
        let v = verify_blob(
            &fixture("real/goreleaser-checksums.txt.sigstore.json"),
            &fixture("real/goreleaser-checksums.txt"),
            &goreleaser(),
            &public_good(),
        )
        .unwrap();
        assert_eq!(v.integrated_time, 1_796_906_719);
    }

    #[test]
    fn a_real_bundle_refuses_a_changed_file() {
        let mut blob = fixture("real/goreleaser-checksums.txt");
        blob.extend_from_slice(b"deadbeef  evil.tar.gz\n");
        let e = verify_blob(
            &fixture("real/goreleaser-checksums.txt.sigstore.json"),
            &blob,
            &goreleaser(),
            &public_good(),
        )
        .unwrap_err();
        assert!(e.contains("another file"), "{e}");
    }

    #[test]
    fn a_real_bundle_refuses_another_signer() {
        let bundle = fixture("real/goreleaser-checksums.txt.sigstore.json");
        let blob = fixture("real/goreleaser-checksums.txt");
        // Another tag of the same workflow (a replayed older release).
        let mut s = goreleaser();
        s.identity = s.identity.replace("v2.20.6", "v2.20.7");
        let e = verify_blob(&bundle, &blob, &s, &public_good()).unwrap_err();
        assert!(e.contains("not from the expected signer"), "{e}");
        // The Sky release signer.
        let e =
            verify_blob(&bundle, &blob, &release_signer("v2.20.6"), &public_good()).unwrap_err();
        assert!(e.contains("anzellai/sky"), "{e}");
        // Another OIDC issuer.
        let mut s = goreleaser();
        s.issuer = "https://accounts.google.com".into();
        let e = verify_blob(&bundle, &blob, &s, &public_good()).unwrap_err();
        assert!(e.contains("OIDC issuer"), "{e}");
        // The source ref extension is checked even when the SAN matches.
        let mut s = goreleaser();
        s.source_ref = Some("refs/heads/main".into());
        let e = verify_blob(&bundle, &blob, &s, &public_good()).unwrap_err();
        assert!(e.contains("source ref"), "{e}");
    }

    /// cosign's own release is signed by a Google service account (an email
    /// identity, no workflow): refused when a workflow identity is expected.
    #[test]
    fn a_non_workflow_identity_is_refused() {
        let e = verify_blob(
            &fixture("real/cosign-checksums.txt.sigstore.json"),
            &fixture("real/cosign-checksums.txt"),
            &release_signer("v3.1.6"),
            &public_good(),
        )
        .unwrap_err();
        assert!(e.contains("no URI identity"), "{e}");
    }

    #[test]
    fn a_tampered_log_entry_is_refused() {
        let blob = fixture("real/goreleaser-checksums.txt");
        let orig: serde_json::Value =
            serde_json::from_slice(&fixture("real/goreleaser-checksums.txt.sigstore.json"))
                .unwrap();
        let run = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut b = orig.clone();
            edit(&mut b);
            verify_blob(
                &serde_json::to_vec(&b).unwrap(),
                &blob,
                &goreleaser(),
                &public_good(),
            )
            .unwrap_err()
        };
        let tl = |b: &mut serde_json::Value| -> serde_json::Value {
            b["verificationMaterial"]["tlogEntries"][0].clone()
        };
        // A moved integrated time breaks the signed entry timestamp.
        let e = run(&|b| {
            let mut t = tl(b);
            t["integratedTime"] = serde_json::json!("1796906720");
            b["verificationMaterial"]["tlogEntries"][0] = t;
        });
        assert!(e.contains("signed timestamp"), "{e}");
        // A log that is not pinned.
        let e = run(&|b| {
            let mut t = tl(b);
            t["logId"]["keyId"] = serde_json::json!("zxGZFVvd0FEmjR8WrFwMdcAJ9vtaY/QXf44Y1wUeP6A=");
            b["verificationMaterial"]["tlogEntries"][0] = t;
        });
        assert!(e.contains("not pinned"), "{e}");
        // An inclusion proof that does not lead to the root.
        let e = run(&|b| {
            let mut t = tl(b);
            t["inclusionProof"]["hashes"][0] =
                serde_json::json!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=");
            b["verificationMaterial"]["tlogEntries"][0] = t;
        });
        assert!(e.contains("inclusion proof"), "{e}");
        // No log entry at all.
        let e = run(&|b| b["verificationMaterial"]["tlogEntries"] = serde_json::json!([]));
        assert!(e.contains("no transparency log entry"), "{e}");
        // A signature that is not over the file.
        let e = run(&|b| {
            b["messageSignature"]["signature"] = serde_json::json!(
                "MEUCIQCmvDUmdw+Lp74Sa1ieQc1y3HPWIf7BTTzNqA03NO7fOwIgKWQVKa0kuI+vtO9P6xVdTAcVidsIrwh7MF+DWjk9gKA="
            )
        });
        assert!(e.contains("does not match the file"), "{e}");
    }

    /// The test PKI of the fixture: a bundle made the way the release
    /// workflow makes one verifies, with the Sky release signer.
    #[test]
    fn the_fixture_bundle_verifies_with_the_test_root() {
        let v = verify_blob(
            &fixture("release/v9.9.9/checksums.txt.sigstore.json"),
            &fixture("release/v9.9.9/checksums.txt"),
            &release_signer("v9.9.9"),
            &test_trust(),
        )
        .unwrap();
        assert!(v.integrated_time > 0);
        // And never against the real root.
        let e = verify_blob(
            &fixture("release/v9.9.9/checksums.txt.sigstore.json"),
            &fixture("release/v9.9.9/checksums.txt"),
            &release_signer("v9.9.9"),
            &public_good(),
        )
        .unwrap_err();
        assert!(e.contains("not pinned"), "{e}");
    }

    #[test]
    fn a_signature_logged_after_the_certificate_expired_is_refused() {
        let e = verify_blob(
            &fixture("expired.sigstore.json"),
            &fixture("release/v9.9.9/checksums.txt"),
            &release_signer("v9.9.9"),
            &test_trust(),
        )
        .unwrap_err();
        assert!(e.contains("not valid when the signature was logged"), "{e}");
    }

    #[test]
    fn merkle_inclusion_matches_rfc_6962() {
        let leaf = |b: u8| -> [u8; 32] {
            let mut h = Sha256::new();
            h.update([0u8, b]);
            h.finalize().into()
        };
        let node = |l: &[u8; 32], r: &[u8; 32]| -> [u8; 32] {
            let mut h = Sha256::new();
            h.update([1u8]);
            h.update(l);
            h.update(r);
            h.finalize().into()
        };
        // Five leaves: root = H(H(H(0,1),H(2,3)), 4).
        let l: Vec<[u8; 32]> = (0..5).map(leaf).collect();
        let (a, b) = (node(&l[0], &l[1]), node(&l[2], &l[3]));
        let ab = node(&a, &b);
        let root = node(&ab, &l[4]);
        assert_eq!(merkle_inclusion(2, 5, l[2], &[l[3], a, l[4]]), Some(root));
        assert_eq!(merkle_inclusion(4, 5, l[4], &[ab]), Some(root));
        assert_ne!(merkle_inclusion(4, 5, l[3], &[ab]), Some(root));
        assert_eq!(merkle_inclusion(5, 5, l[4], &[ab]), None);
    }

    /// The pinned trust root is the one the module docs name. A change here
    /// is a trust decision: update the SHA-256 on purpose.
    #[test]
    fn the_pinned_trust_root_is_the_documented_one() {
        let h = |pem: &str| hex(&sha256(pem.as_bytes()));
        assert_eq!(
            h(FULCIO_ROOT_PEM),
            "dcf166eebe7cbd9760947a88213d94e656349c647d439569dc76a275f05b7159"
        );
        assert_eq!(
            h(FULCIO_INTERMEDIATE_PEM),
            "ac5a60ca80f473f8b7742111f9eb49bf7dbd8f03f41a5b39d58b62b6f0de4d0f"
        );
        assert_eq!(
            h(REKOR_PEM),
            "dce5ef715502ec9f3cdfd11f8cc384b31a6141023d3e7595e9908a81cb6241bd"
        );
        // The Rekor log id (the bundle's logId.keyId) of the pinned key.
        assert_eq!(
            hex(&sha256(&pem_to_der(REKOR_PEM).unwrap())),
            "c0d23d6ad406973f9559f3ba2d1ca01f84147d8ffc5b8445c224f98b9591801d"
        );
    }

    /// install.sh carries the same trust root, byte for byte.
    #[test]
    fn install_sh_pins_the_same_trust_root() {
        let sh = std::fs::read_to_string(format!(
            "{}/../../../install.sh",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        for (name, pem) in [
            ("FULCIO_ROOT_PEM", FULCIO_ROOT_PEM),
            ("FULCIO_INTERMEDIATE_PEM", FULCIO_INTERMEDIATE_PEM),
            ("REKOR_PEM", REKOR_PEM),
        ] {
            let start = format!("SKY_{name}='");
            let at = sh
                .find(&start)
                .unwrap_or_else(|| panic!("install.sh has no {start}"));
            let rest = &sh[at + start.len()..];
            let end = rest.find('\'').unwrap();
            assert_eq!(rest[..end].trim(), pem.trim(), "install.sh {name} differs");
        }
    }
}
