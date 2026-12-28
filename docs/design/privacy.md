# Std.Privacy: personal data that cannot leak by accident

Status: design, not built. Roadmap issue: see the v1 milestone ("Std.Privacy").

## Goal

An app marks its personal data once. Sky then makes sure that every value made
from that data is handled by a rule when it leaves the program: written to a
log, sent to telemetry, put in an export, sent to a model or to another
service. The app keeps using the values as plain `String`s. The rules are
defaults set with builders, and a single call can override them on purpose.

Three requirements drive the design:

1. **Little change to app code.** No new wrapper type. `user.email` stays a
   `String`, every signature stays the same.
2. **No silent leak through hand-built strings.** `"signup " ++ user.email`
   must be covered, not only values that pass through a codec.
3. **Storage keeps the real value.** Most of the time the database must hold
   the value itself, so the default for storage is to write it unchanged.

## 1. Classify data where it is declared

A class is a `-- @privacy <class>` tag in the type declaration itself, not a
string in a separate list. The tag moves with the field when the field is
renamed or the type moves to another module, and two types with the same name
in different modules cannot clash. Sky already reads tags of this form
(`-- @stability`).

A tag at the end of a field line classifies that field:

```elm
type alias User =
    { name : String -- @privacy person.name
    , email : String -- @privacy contact.email
    , phone : Maybe String -- @privacy contact.phone
    , plan : String
    }
```

A tag on the line above a type classifies every value of that type, wherever
it is used (a field, a list, a `Dict` value, a Msg argument):

```elm
-- @privacy contact.address
type alias Address =
    { line1 : String, city : String, postcode : String }
```

The tag is part of the program, not free text, so the compiler checks it:

- An unknown tag (`-- @privcy email`) or an unknown class
  (`-- @privacy emial`) is a compile error that names the nearest correct
  word. A tag can never be silently ignored.
- A tag on anything other than a field line or a type declaration is a compile
  error.
- `sky fmt` keeps each tag on its line and aligns the tags of one record.
- LSP hover on a field or type shows its class, and `sky doc` lists it.
- A field whose name looks like personal data (`email`, `phone`, `dob`,
  `address`, `ip`, `notes`) and has no tag gets a warning. `-- @privacy none`
  states on purpose that it is not personal data and stops the warning.
- `sky audit --privacy` lists the untagged fields that look like personal
  data, with the tag it suggests for each. The developer adds the tags. No
  command writes them into the source.

Classes are a closed, dotted list in the style of the Fides taxonomy, so a
rule can name a whole group (`contact`) or one class (`contact.email`):

| Group | Classes |
|---|---|
| `person` | `person.name`, `person.birthdate`, `person.gender` |
| `contact` | `contact.email`, `contact.phone`, `contact.address`, `contact.postcode` |
| `identifier` | `identifier.national`, `identifier.passport`, `identifier.account` |
| `network` | `network.ip`, `network.device` |
| `location` | `location.precise`, `location.approximate` |
| `financial` | `financial.card`, `financial.bank`, `financial.income` |
| `special` | `special.health`, `special.biometric`, `special.religion`, `special.politics` (GDPR Article 9) |
| `free_text` | `free_text` (text a person typed, always scanned, see section 7) |
| `none` | `none` (says on purpose that a field is not personal data) |

A project adds its own class in the policy (`Privacy.customClass
"custom.loyaltyid"`). Custom classes start with `custom.`, so they never clash
with a class a later Sky release adds.

A type the app cannot edit (from a Go binding, a generated module or the
stdlib) is classified in the policy by its fully qualified name, the one form
that cannot clash. The build checks the name and refuses it when the type can
carry a tag itself:

```elm
privacy =
    Privacy.policy
        |> Privacy.classifyExternal "Stripe.Customer.email" Privacy.Email

app =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withPrivacy privacy
```

The policy is read at build time (a top-level value built from literals, like
`App.withAppUrl`), because the compiler uses it. It holds the rules (sections 3
and 4). Classification lives on the types.

## 2. Purposes: where data leaves the program

Every stdlib function that moves data out of the process belongs to one
purpose. The stdlib marks it, so app code does not.

| Purpose | Sinks |
|---|---|
| `Storage` | `Std.Db`, `Std.Db.Store`, `File` writes, `Std.Durable` journals, session state |
| `Display` | the signed-in user's own page (Sky.Live view, Sky.Spa model) |
| `Logs` | `Std.Log`, error text, classified panics, crash reports |
| `Telemetry` | OTel spans and attributes, metrics labels |
| `Audit` | `Std.Audit` events |
| `Analytics` | `Std.Analytics` sinks |
| `Ai` | `Std.Ai` prompts, tool arguments, `Std.Ai.Dataset`, traces |
| `Export` | `Csv`, `Std.Office.Xlsx` / `Docx`, `sky db export`, `App.api` file downloads |
| `ThirdParty` | outbound `Http`, `WebSocket`, `Email` to another party, Go FFI calls |
| `Console` | the Sky Console data browser |

## 3. Actions and the default for each purpose

Actions: `Allow` (the real value), `Redact` (`[email]`), `Mask`
(`a••@example.com`), `Pseudonym` (HMAC-SHA256 with a `Secret` key, one key
for each purpose: the same person gives the same value inside one purpose, so
joins and counts still work, but values from two purposes cannot be joined.
Never a plain hash, which anyone can reverse by hashing known emails, see EDPB
Guidelines 01/2025 footnote 23), `Generalise`
(postcode to its district, a birth date to its year, an IP to its /24),
`Encrypt` (`Crypto.xchachaSeal` with a `Secret` key), `Drop` (the value or
column is left out), `Deny` (a build error, see section 6).

Built-in defaults, chosen so that a new app is safe and storage is unchanged:

| Purpose | Default |
|---|---|
| `Storage` | `Allow` |
| `Display` | `Allow` |
| `Logs` | `Redact` |
| `Telemetry` | `Redact` |
| `Audit` | `Mask` |
| `Analytics` | `Pseudonym` |
| `Ai` | `Pseudonym` |
| `Export` | `Mask` |
| `Console` | `Mask` (an operator can reveal one value; each reveal is an audit event) |
| `ThirdParty` | `Deny` |

The app changes a default with builders. The most specific rule wins:

```elm
privacy =
    Privacy.policy
        |> Privacy.on Privacy.Analytics Privacy.Drop                       -- purpose default
        |> Privacy.onClass Privacy.Health Privacy.Storage Privacy.Encrypt  -- class + purpose
        |> Privacy.withPseudonymKey Privacy.Analytics (Secret.fromEnv "PRIVACY_ANALYTICS_KEY")
        |> Privacy.withPseudonymKey Privacy.Ai (Secret.fromEnv "PRIVACY_AI_KEY")
```

A rule for one field goes in its tag, after the class, so it also moves with
the field:

```elm
    , email : String -- @privacy contact.email export=allow
```

Order of precedence, highest first:

1. a call-site override (section 4);
2. a rule in the field's tag (one field, one purpose);
3. `onClass` (one class, one purpose);
4. `on` (one purpose);
5. the built-in default above.

Weakening a default is code only, as for every other Sky security setting. An
environment variable may only make a rule stricter
(`SKY_PRIVACY_<PURPOSE>=redact`).

## 4. Overriding a rule at one call

A function that really needs the real values says so at the call, with a
reason:

```elm
monthEndExport : List Customer -> Task Error String
monthEndExport customers =
    Csv.encode customerColumns customers
        |> Privacy.override Privacy.Export Privacy.Allow "finance month-end reconciliation"
```

- `Privacy.override purpose action reason task` runs the task with that action
  for that purpose, inside the task only.
- The reason must be a literal or a top-level `String` constant, so a reviewer
  can read it.
- Each run writes an `Std.Audit` event (`privacy.override`, the purpose, the
  action, the reason, the call site, the actor when there is one).
- `sky doc --evidence privacy` lists every override with its file, line and
  reason.
- A policy can lock a purpose so that no call may weaken it:
  `Privacy.lock Privacy.ThirdParty`. An override of a locked purpose is a
  compile error.
- `Privacy.reveal reason value` gives the real value of one expression for any
  purpose. It is easy to grep, audited and listed, like `Secret.reveal`.

## 5. How the compiler follows the data

A codec mark alone covers only the paths that use the codec. To cover
`"signup " ++ user.email`, a helper that returns part of an email, or a record
that holds one, the compiler tracks a label:

- Reading a classified field gives a value with that class label.
- A label goes through every operation that keeps information: `++`,
  `String.*`, `List.map`, record and tuple construction, `case` branches, your
  own functions. A function's labels are inferred like its type, so no
  annotation is needed and no signature changes.
- At a sink, the compiler applies the action. For a string made with `++`, only
  the labelled parts change: `Log.info ("signup " ++ user.email)` writes
  `signup [email]`. For a value from an opaque function, the whole value takes
  the action.
- Functions that remove the information (`String.length`, `==` used as a
  condition) do not carry the label into their result.

This work is in the type checker. It starts with the architecture review the
repo requires for a `ty` change (`docs/rust-rewrite/13-change-verification-and-edge-cases.md`).

## 6. Deny

When a flow reaches a purpose whose action is `Deny`, the build stops:

```
[E2030] Personal data flows to a third party
  User.email reaches Http.post at src/Billing.sky:42 (purpose ThirdParty, action Deny).
  Fix: send a pseudonym (Privacy.override ThirdParty Pseudonym "…"),
  or allow it for this field: -- @privacy contact.email thirdparty=allow
```

In the first phase this is the warning `[W2030]`. It becomes the error in a
minor release, with a migration note.

## 7. A second layer at run time

The `Logs`, `Telemetry`, `Ai` and `Export` paths also run the
`Std.Ai.Dataset.Scrub` patterns (emails, card numbers with Luhn, IBAN with mod
97, phone numbers, US SSN, UK NINO). That catches personal data that was never
classified, for example text a user typed into a search box. `FreeText` fields
are always scanned.

## 8. Evidence for ISO 27001, ISO 27701 and SOC 2

The classification lives only in the source. The evidence is generated from
it and is never edited by hand, because a separately kept list drifts from
the code (the Fides manifest generator was removed in 2.94.0 for this reason,
and Databricks built a separate system to find new, unlabelled columns).

- `sky doc --evidence privacy` writes the files: the field inventory by fully
  qualified path, a coverage map (the action for each purpose and class), the
  list of overrides with their file, line and reason, and a draft GDPR
  Article 30 record of processing.
- The draft record has a section only a person can write: the purposes in
  business terms, the legal basis, the recipients and the retention. The code
  cannot know these. The gate checks that the section is present and dated.
- The files are committed. CI generates them again and fails on a difference,
  as `sky db check` does, so they cannot go out of date.
- `sky audit --privacy` is the CI gate: it fails on a tag with an unknown
  class, on a `Deny` flow, on an override of a locked purpose and on stale
  evidence files. It lists untagged fields that look like personal data.
  There is no separate `sky privacy` command: a kind of output is a flag of
  `sky doc`, and a gate is a flag of `sky audit`.
- Controls it supports: ISO 27001 A.5.34 (privacy and protection of PII) and
  A.8.11 (data masking), ISO 27701, SOC 2 C1 and the privacy criteria, GDPR
  Article 25 (data protection by design and by default).

Sky gives the controls and the evidence. Certification still needs the
organisation's processes and an auditor.

## 9. What stays outside

- Go code past an FFI call. FFI is `ThirdParty`, so the default is `Deny`.
- Data written before adoption. A generated migration
  (`sky db migrate --gen` after an `Encrypt` storage rule) can encrypt or
  pseudonymise a column once.
- Side channels such as a value's length or timing.
- Under GDPR a pseudonym is still personal data for whoever holds the key
  (CJEU C-413/23 P, EDPS v SRB, 4 September 2025). Only `Redact`,
  `Generalise` and `Drop` can make a value anonymous. The generated record
  never calls masked or pseudonymised output anonymous.
- Pseudonym keys need a rotation plan (EDPB Guidelines 01/2025, para 91). A
  new key changes every pseudonym of that purpose, so a rotation is a planned
  migration, not a silent change.

## 10. Delivery

1. **Phase 1 (patch):** `Std.Privacy` (policy, classes, purposes, actions,
   override, lock, reveal), the actions on structured paths (records passed to
   `Std.Log`, the Console, exports, `Std.Ai`, `Std.Analytics`, audit), the
   run-time scanners, `sky doc --evidence privacy`.
2. **Phase 2 (minor):** the compiler label inference and sink rewriting,
   `[W2030]`, `sky audit --privacy`.
3. **Phase 3 (minor):** `Deny` becomes `[E2030]`, with a migration note.
