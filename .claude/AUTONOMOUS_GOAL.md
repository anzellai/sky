# Autonomous goal: Sky v0.32.6 security release (verbatim, set 2026-12-02)

Branch `fix/v0326-security`, cut from main 8533b8fe0 (v0.32.5). The v0.32.3 to v0.32.5 mandate is complete.

> Q: Do you want me to plan and run v0.32.6 under the current mandate?
>
> yes and please fix recommended + whatever you can fix based on your finding. (no need to update [a private WIP app, see the private companion] it's still WIP).
> but we need the CI built with all the suggested tools in sky repo, so we're definitely moving to extremely safe language + build apps.

Added 2026-12-03, after news of AI-found weaknesses in encryption:

> i think we need to reassess the algo or encryption what we use today, and minimise vulns as much as possible, like using crypto lib + highly/complex/harder to crack algo

Configuration rule (user, binding):

> remember we use withX pattern by default with fallback + env var at last or not at all. so code discovery is explicit rather than implicit

The standing mandate still holds: unattended PIV loops; after the release is verified, merge, tag and redeploy all private apps (one gets a QA deploy only, never a `v*` tag; see the private companion).

## The agreed scope

1. Fix every confirmed finding of the security audit (compiler, runtime, Sky.Spa trust, HTTP edge, DoS, HTML sinks, outbound HTTP, XML, supply chain), each with a red-green test.
2. User decisions: strict record narrowing at the floor (authorised); Sky.Spa `Error` text redacted in production; checked Int overflow with explicit wrap functions; SSRF guard (metadata and link-local always refused, private ranges refused with `Http.publicOnly`).
3. Security tooling in the Sky repo CI: govulncheck, cargo-audit, cargo-deny, CodeQL, secret scanning, Dependabot for Go modules and Cargo, fuzzing, a route attack matrix, a Sky.Spa forged-RPC fuzz, a production-defaults boot test, nested exhaustiveness.
4. Crypto reassessment: keep hybrid post-quantum TLS, an opt-in hybrid X25519 + ML-KEM-768 for `Kx` / `Noise`, Argon2id for new password hashes, weak hashes marked legacy, EdDSA tokens, minimum key sizes.
5. Every Dependabot alert closed; minimum Go 1.26.
6. One tag, v0.32.6. A bug found during the work ships in it.

Done is decided only by an independent Judge against the words above.
