# [E2023] INVALID ORIGIN

`Origin.fromString` is given an argument that is not a valid origin literal.

```text
-- INVALID ORIGIN ---------------------------------- src/Main.sky:9:23 [E2023]

 7 | payments : Origin
 8 | payments =
 9 |     Origin.fromString "https://api.example.com/v1"
   |                       ^^^^^^^^^^^^^^^^^^^^^^^^^^^^

this literal is not a valid origin: it has a path; an origin is
scheme://host[:port] (give the path to Http.atOrigin). See
docs/errors/E2023-invalid-origin.md
```

Added in v0.35.6.

## Why it is refused

An `Origin` (`Sky.Core.Http.Origin`) says where an outbound request may go:
the scheme, the host and the port. `Http.atOrigin origin segments` builds a
request under it, with each path segment encoded, so data from a request can
choose the path but never the host. That holds only when the origin itself
does not come from data. So the compiler accepts `Origin.fromString` with a
string literal only, and checks the literal with the same rules as the
runtime (`runtime-go/rt/testdata/origin-cases.tsv` holds the shared cases).

`[E2023]` is reported for:

- a literal that is not an origin (the message names the reason, never the
  rest of the value),
- an argument that is not a string literal: a variable, a constant, a
  `++` chain, an interpolated string,
- `Origin.fromString` used as a value: `List.map Origin.fromString urls`,
  `Origin.fromString >> f`, `f = Origin.fromString`.

The allowed forms are `Origin.fromString "https://api.example.com"`,
`"https://api.example.com" |> Origin.fromString` and
`Origin.fromString <| "https://api.example.com"`.

## What an origin is

`http://` or `https://`, a host and an optional port, with at most one
trailing `/`:

| Accepted | Canonical form |
|---|---|
| `https://api.example.com` | `https://api.example.com` |
| `HTTPS://API.Example.com:443/` | `https://api.example.com` |
| `http://127.0.0.1:8095` | `http://127.0.0.1:8095` |
| `http://[::1]:8080` | `http://[::1]:8080` |

Refused, never stripped: user info (`https://user@host`), a path, a query, a
fragment, another scheme, an empty host or label, a trailing dot, a
backslash, `%`, a host that is not ASCII (write the `xn--` form), an IPv6
zone, an empty port, a port with a leading zero or outside 1 to 65535, and a
numeric host that is not a plain dotted IPv4 address (`127.1`,
`0x7f.0.0.1`, `2130706433`).

## How to fix it

- A host that is the same in every environment: write it as a literal,
  `Origin.fromString "https://api.github.com"`.
- A host that changes per environment (local, test, production): read it
  from a variable, `Origin.fromEnv "PAYMENTS_URL"`, or with a local default,
  `Origin.fromEnvOr "PAYMENTS_URL" (Origin.fromString "http://127.0.0.1:8095")`.
  With a literal name the program checks the variable when it starts and
  stops (exit 1) when it is missing or invalid.
- A path: give it to `Http.atOrigin origin [ "v1", "payments", id ]`.
- A URL that a user or a partner supplies (a webhook, a link preview):
  this is not an origin from configuration. Send it with
  `Http.defaultRequest url |> Http.publicOnly`, which refuses private and
  metadata addresses at connect time.

See [`docs/security/check-security.md`](../security/check-security.md#sky-ssrf).
