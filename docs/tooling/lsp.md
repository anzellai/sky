# Language Server

`sky lsp` starts the Sky Language Server over JSON-RPC on stdin/stdout.
It's used by the Helix, Zed, and VS Code integrations, and any
LSP-aware editor.

The server runs **inline** — `sky lsp` is served by the single `sky`
binary, so there is no separate `sky-lsp` process to install or locate.
Point your editor at `command = "sky", args = ["lsp"]` and make sure
`sky` is on the editor's `PATH` (GUI editors often don't inherit your
shell `PATH` — use an absolute path or launch the editor from a shell
if hover/completion don't appear). The stdlib is resolved from the
compiler's embedded copy, so hover, completion, and go-to work in any
project — not only inside the compiler repo.

**LSP contract**: every USED symbol class has hover + goto-definition
coverage. The gate asserts an exact case count, `LSP_EXPECTED` in
`rust/crates/xtask/src/harness/bodies.rs` (52 in v0.29.0), so a case that
silently stops running fails the build. The count is 17 symbol-class +
32 corpus + 3 realffi. Take the total from `LSP_EXPECTED`, not from this
page.

The 17 symbol-class cases run via the headless Neovim gate driver
(`scripts/lsp-test-nvim.{lua,sh}`):

- hover-task-run, hover-field, hover-type-name
- hover-function-use, hover-ctor-use, hover-lambda-param,
  hover-case-pattern, hover-kernel-call
- goto-def-type-name, goto-def-function, goto-def-ctor,
  goto-def-let-binding, goto-def-lambda-param, goto-def-field
- completion-qualified-insert-text, completion-field,
  completion-let-binding

The 32 corpus cases (`scripts/lsp-corpus-nvim.lua`) cover cross-module
resolution, diagnostics as an editor renders them, and a real app.

The 3 `realffi` cases (`scripts/lsp-test-skyshop.lua`) run against
`examples/13-skyshop` and its generated Stripe SDK surface, the largest
FFI surface in the repository: hover on an FFI constructor and an FFI
function must show their signatures, and completion after `Stripe.set`
must offer `setKey`. `scripts/lsp-test-nvim.sh` runs all three groups
and runs `sky install` in `examples/13-skyshop` first when its
`sky-ffi/` surface is missing.

`nvim` is a prerequisite: without it the gate FAILS and names what to
install. `SKY_LIVE_TESTS=skip` is the one way to skip it, and the skip is
printed. CI installs Neovim in every job that runs the gate.

## Capabilities declared

From `serverCapabilities` in the Rust LSP crate (`rust/crates/sky-lsp`):

| Capability | Provided | Notes |
|------------|----------|-------|
| `textDocument/hover` | yes | Renders type + doc comment |
| `textDocument/definition` | yes | Jumps across module + FFI boundaries |
| `textDocument/declaration` | yes | Alias of definition |
| `textDocument/documentSymbol` | yes | Module-level + nested symbols |
| `textDocument/formatting` | yes | Delegates to `Sky.Format` |
| `textDocument/references` | yes | Finds use-sites across the project |
| `textDocument/rename` + `prepareRename` | yes | WorkspaceEdit with per-file TextEdits |
| `textDocument/signatureHelp` | yes | Parameter info while typing a call (v0.15.48+: per-parameter `[startOffset, endOffset]` ranges so editors highlight the active argument in-place) |
| `textDocument/codeAction` | yes | `quickfix` + `source.organizeImports` kinds |
| `textDocument/semanticTokens/full` | yes | Syntactic highlighting; `<-` of a bind line is a keyword token |
| `textDocument/completion` | yes | Triggered on `.` (qualified-name) |
| `textDocument/inlayHint` | yes | ` : T` after an unannotated top-level value, a `let` binding with no annotation, and each name a bind line binds |
| `textDocument/didSave` / `didClose` | yes | Re-reads changed files from disk; a closed document reads its file again and its diagnostics are cleared |
| `workspace/didChangeWatchedFiles` | yes | Re-reads changed files; registered dynamically when the client allows it. A once-a-second disk check covers clients that do not |
| `workspace/symbol` | **yes** | Project-wide symbol search. This row said "no — use `documentSymbol` per-file"; the server advertises `workspace_symbol_provider: Some(OneOf::Left(true))` (`rust/crates/sky-lsp/src/server.rs:86`), handles it at `:243`, and has a dedicated test (`sky-lsp/tests/workspace_symbol.rs`) |

## What hover shows

| Cursor on | Hover |
|-----------|-------|
| A function or value (local, imported, qualified, stdlib, kernel) | `name : type`, then its `-- \|` (or `{-\| -}`) doc comment |
| A record field: `r.f`, `{ f = … }`, `{ r \| f = … }`, `{ f }` pattern, `.f` accessor, or `f : T` in a `type alias` | `f : T` with the type the alias declares (`user : User`), then ``Field of `Alias` `` |
| A type name (in an annotation, qualified `T.User`, or a declaration) | The declaration source (`type alias User = { … }`, `type Shape = Circle Float \| …`), then its doc |
| A builtin type (`Maybe`, `Result`, `List`, `Task`, `Int`, …) | Its definition and a one-line description |
| A constructor (in an expression or a pattern) | `Ctor : args -> Type`, then the doc of its type |
| A type variable | `a` — Type variable |
| `<-` of a bind line (`p <- e`) | The `andThen` the checker chose (`Sky.Core.Task.andThen`), its type, and the type the pattern binds. Go-to-definition on `<-` opens that `andThen` |

A field names its alias when the record type at the cursor is closed and has
the same field set as exactly one alias, or when one alias alone has a
compatible field set. Otherwise hover shows the inferred field type without an
alias. Go-to-definition uses the same match, so a field jumps to the alias
declaration in whichever module declares it. Hover works in a file with a type
error elsewhere and on unsaved edits (`didChange`). Positions are UTF-16, as
the LSP specifies.

## What gets indexed

The LSP discovers symbols from:

- Project `src/` tree (recursive `.sky`).
- Embedded Sky stdlib (`Sky.Core.*`, `Std.*`, `Sky.Live`, `Sky.Http.*`).
- `sky-ffi/*.kernel.json` (the pinned FFI signatures; `.skycache/ffi/` is the fallback for an older project). Go to definition on a Go binding opens its line in `sky-ffi/<slug>.skyi`, or its entry in the `kernel.json` when the `.skyi` is absent.
- `.skydeps/<pkg>/src/` for Sky source dependencies.

- The source roots of local path dependencies (`sky add ./dir`, a
  `{ path = "..." }` entry in `[dependencies]`).

### When files change on disk

The LSP keeps each indexed file's modification time and size. Once a second,
and at once on `didSave`, `didClose` and `workspace/didChangeWatchedFiles`, it
compares them with the disk. A changed file is read again, a new file under an
indexed root is added, a deleted module loses its declarations, and a changed
`sky-ffi/` reloads the Go surface. Then the diagnostics of every open document
are published again. So a library edited in another editor, `sky update`, or a
`git pull` reaches hover, completion and diagnostics with no editor restart.

A file the editor holds open is the exception: its text comes from the editor,
not the disk, until the editor closes it. An edit to an open module also
publishes the diagnostics of the other open documents, because they may import
it. A client that supports dynamic registration is asked to watch `**/*.sky`,
`**/sky.toml` and `**/*.kernel.json` as well.

The LSP **does NOT** index:

- `.skycache/go/*.go` — generated Go FFI wrappers.
- `.skycache/lowered/` — named in the watcher's exclude list. **Note it is not a
  real cache**: `grep -rn 'lowered' rust/crates --include='*.rs'` finds the
  string exactly once, in a `is_watched_change_excludes_generated_dirs` test
  fixture (`rust/crates/sky/src/main.rs:5028`). Nothing reads or writes that
  directory.
- `sky-out/` — compiled output.
- `target/`, `node_modules/`, `legacy-*/`, `bootstrap/` — hard-coded skips.

## Editor configuration

### Helix

`~/.config/helix/languages.toml`:

```toml
[[language]]
name = "sky"
scope = "source.sky"
file-types = ["sky"]
indent = { tab-width = 4, unit = "    " }
auto-format = true
formatter = { command = "sky", args = ["fmt", "--stdin" ] }
comment-tokens = "--"
# Ideally block-comment-tokens should be '{ start = "{-\n", end = "\n-}"}',
# but `sky fmt` deletes the code when newlines are included.
# TODO: fix `sky fmt` command?
block-comment-tokens = { start = "{-", end = "-}"} 
language-servers = ["sky-lsp"]

[language-server.sky-lsp]
command = "sky"
args = ["lsp"]

[[grammar]]
name = "sky"
source = { git = "https://github.com/anzellai/tree-sitter-sky", rev = "main" }
```

Then fetch and build:

```bash
hx --grammar fetch
hx --grammar build
```

Finally copy some needed files:

```bash
curl --create-dirs --output-dir ~/.config/helix/runtime/queries/sky \
  -O https://raw.githubusercontent.com/anzellai/tree-sitter-sky/refs/heads/main/queries/highlights.scm \
  -O https://raw.githubusercontent.com/anzellai/tree-sitter-sky/refs/heads/main/queries/locals.scm \
  -O https://raw.githubusercontent.com/anzellai/tree-sitter-sky/refs/heads/main/queries/tags.scm

```

### Zed

Zed can't register a brand-new language from project settings alone — it needs
an **extension**. Use the community Sky extension, which wires the
`tree-sitter-sky` grammar for highlighting and runs `sky lsp` for hover /
completion / goto / rename / format:

**[github.com/TheGB0077/sky-zed](https://github.com/TheGB0077/sky-zed)**

It isn't in the Zed extension registry, so install it as a dev extension:

```bash
git clone https://github.com/TheGB0077/sky-zed
```

Then in Zed: **Extensions** (`cmd-shift-x` / `ctrl-shift-x`) →
**Install Dev Extension** → select the cloned `sky-zed` folder. Zed builds the
extension, fetches the grammar, and registers `.sky` files.

Two things need to be on Zed's `PATH`:

- **`sky`** — the extension locates the binary with `which sky` and runs
  `sky lsp`.
- **Rust / `cargo`** — Zed compiles the `tree-sitter-sky` grammar and the WASM
  extension itself when you install the dev extension, so a Rust toolchain
  (`rustup` / `cargo`) must be available. Install from
  [rustup.rs](https://rustup.rs) if you don't have it.

GUI editors often don't inherit your shell `PATH`, so launch Zed from a shell,
or put both on the system `PATH`.

> The older `.zed/config.json` snippet these docs used to show never worked on
> modern Zed — settings can only configure languages Zed already knows, not
> define a new one. The extension above is the supported path.

### VS Code

No official extension yet. The LSP is standards-compliant so any generic LSP client extension (e.g. "LSP Language Client") works.

## Feature completeness matrix

| Feature | Top-level funcs | Local bindings | Imported names | ADT ctors | Record fields | FFI imports | Kernel funcs |
|---------|-----------------|----------------|----------------|-----------|---------------|-------------|--------------|
| Hover type | yes | yes | yes | yes | yes | yes | yes |
| Goto definition | yes | yes | yes | yes | partial (record field hops to type decl) | yes (to its line in the generated `sky-ffi/<slug>.skyi`) | yes (to kernel decl in stdlib or `.skyi`) |
| References | yes | yes | yes | yes | partial | no — generated bindings are excluded from index | yes |
| Rename | yes | yes | yes, but only inside the current project (doesn't rewrite dependency code) | yes | partial | no — FFI names are generated | no — kernel names are structural |
| Completion | qualified-name after `.` | not surfaced | yes after module alias `.` | yes inside pattern | yes after `record.` | yes after FFI module alias `.` | yes after `String.`/`List.` etc. |
| Signature help | yes | yes | yes | yes | n/a | yes | yes |

## Known limitations

- **Unqualified completion is not surfaced.** Typing a bare identifier does not propose suggestions; only `.`-triggered qualified completion fires.
- **Single-project workspaces only.** Nested `sky.toml` projects under the workspace root are not recognised.
- **Rename does not touch dependencies.** Renaming a symbol exported by a Sky source dep does not rewrite `.skydeps/` (those are cloned read-only).
- **No code lens.** Inlay hints show inferred types (see the capability table), but there is no code lens.

## Debugging

> **None of the three debugging affordances documented here exist.** This
> section listed a log at `~/.cache/sky/lsp.log`, `SKY_LSP_DEBUG=1` for
> verbosity and `SKY_LSP_TRACE=1` for JSON-RPC tracing.
> `grep -rn 'SKY_LSP_DEBUG\|SKY_LSP_TRACE\|lsp.log' rust runtime-go` returns
> nothing. There is no log file and neither variable is read. Use your
> editor's own LSP trace (`"sky.trace.server": "verbose"` in VS Code,
> `vim.lsp.set_log_level` in Neovim) until a server-side one is added.

## Performance

- Parse + canonicalise are on the critical path for every save.

> **The two figures that were here are not measurements of this server.** They
> read: "Whole-project cold start on the Sky compiler itself (~15k LoC
> Haskell): ~600 ms" and "Warm hover: < 50 ms for any symbol", alongside
> "Type-check is incremental per module using `.skycache/lowered/` cached
> state". The benchmark subject named — the Haskell compiler tree — is no
> longer the compiler, there is no `.skycache/lowered/` state (see "What gets
> indexed"), and no run artefact backs either number. They are removed rather
> than restated; `rust/crates/sky-lsp` has not been benchmarked.
