//! What `sky check --security` knows: the rules, the dangerous calls of the
//! stdlib (sinks), the calls that make a value safe (sanitisers), and the Go
//! packages whose FFI calls count as dangerous.
//!
//! The catalogue is data, so a test can remove the entries of one rule and see
//! that rule's findings go (the mutation test in `tests/security_rules.rs`).

/// One rule, with the text and the numbers that the SARIF output carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The SARIF `ruleId`, also used in suppression comments.
    pub id: &'static str,
    /// The SARIF `name` (PascalCase).
    pub name: &'static str,
    /// The CWE number.
    pub cwe: u32,
    /// GitHub's `security-severity`, 0.0 to 10.0.
    pub security_severity: &'static str,
    /// The SARIF `level`: `error` or `warning`.
    pub level: &'static str,
    /// `high` or `medium`, the SARIF `precision` property.
    pub precision: &'static str,
    pub short: &'static str,
    pub full: &'static str,
    /// How to fix it. Plain text. The SARIF help and the text output use it.
    pub help: &'static str,
}

pub const SQL_INJECTION: &str = "sky/sql-injection";
pub const COMMAND_INJECTION: &str = "sky/command-injection";
pub const PATH_TRAVERSAL: &str = "sky/path-traversal";
pub const SSRF: &str = "sky/ssrf";
pub const XSS: &str = "sky/xss";
pub const OPEN_REDIRECT: &str = "sky/open-redirect";
pub const FFI_UNTRUSTED_INPUT: &str = "sky/ffi-untrusted-input";
pub const SECRET_IN_LOG: &str = "sky/secret-in-log";
pub const HARDCODED_SECRET: &str = "sky/hardcoded-secret";

/// Every rule, in the order the SARIF `rules` array lists them.
pub const RULES: &[Rule] = &[
    Rule {
        id: SQL_INJECTION,
        name: "SqlInjection",
        cwe: 89,
        security_severity: "8.8",
        level: "error",
        precision: "high",
        short: "Untrusted data in SQL text",
        full: "Data from an HTTP request or from the page reaches the SQL text of a Std.Db call. \
               The database runs that text as SQL, so the sender can change the query.",
        help: "Keep the SQL text constant. Put each value in the parameter list: \
               `Db.query db \"SELECT * FROM users WHERE name = ?\" [ name ]`. For a table or \
               column name, choose it from a fixed list with `case`.",
    },
    Rule {
        id: COMMAND_INJECTION,
        name: "CommandInjection",
        cwe: 78,
        security_severity: "9.8",
        level: "error",
        precision: "high",
        short: "Untrusted data in a command",
        full: "Data from an HTTP request or from the page names the program that \
               Sky.Core.Process runs, or reaches the arguments of a shell (`sh -c`). \
               The sender can then run any command on the server.",
        help: "Use a fixed program name. Do not run a shell. Give each value as its own \
               argument: `Process.run \"convert\" [ inputPath, outputPath ]`. Check a value \
               against a fixed list before you use it.",
    },
    Rule {
        id: PATH_TRAVERSAL,
        name: "PathTraversal",
        cwe: 22,
        security_severity: "7.5",
        level: "error",
        precision: "high",
        short: "Untrusted data in a file path",
        full: "Data from an HTTP request or from the page reaches the path of a Sky.Core.File \
               call. A path with `..` or an absolute path reads or writes a file outside the \
               folder you meant.",
        help: "Resolve the path inside a fixed folder first: \
               `File.resolveWithin root name |> Task.andThen File.readFile`, or \
               `Path.safeJoin root name`.",
    },
    Rule {
        id: SSRF,
        name: "ServerSideRequestForgery",
        cwe: 918,
        security_severity: "9.1",
        level: "error",
        precision: "high",
        short: "Untrusted URL in an outbound request",
        full: "Data from an HTTP request or from the page chooses where an outbound \
               Sky.Core.Http request goes (its URL, or the variable that holds its origin), and \
               private addresses are allowed. The sender can make the server call a service on \
               its own network.",
        help: "Build the request with `Http.atOrigin` from an `Origin` (config or literal: \
               `Origin.fromEnv \"API_URL\"`, `Origin.fromString \"https://api.example.com\"`); \
               for URLs that users supply, `Http.publicOnly` (or `App.withPublicEgress` for every \
               request). `App.withOriginsOnly` refuses every request not built with \
               `Http.atOrigin`. Never let request data choose the variable of `Origin.fromEnv`.",
    },
    Rule {
        id: XSS,
        name: "CrossSiteScripting",
        cwe: 79,
        security_severity: "6.1",
        level: "warning",
        precision: "high",
        short: "Untrusted data in raw HTML",
        full: "Data from an HTTP request or from the page reaches HTML that is not escaped \
               (`Html.raw` or `Server.html`). A script in it runs in the visitor's browser.",
        help: "Build the view with Std.Ui or Std.Html elements and `text`, which escape every \
               value. If you must build HTML text, escape each value with `String.htmlEscape` \
               or `Html.escapeHtml`.",
    },
    Rule {
        id: OPEN_REDIRECT,
        name: "OpenRedirect",
        cwe: 601,
        security_severity: "6.1",
        level: "warning",
        precision: "high",
        short: "Untrusted redirect target",
        full: "Data from an HTTP request or from the page is the target of `Server.redirect`. \
               A link to your site can then send the visitor to any other site.",
        help: "Use `Server.redirectLocal`. It sends a target that is not a path on this site \
               to `/`.",
    },
    Rule {
        id: FFI_UNTRUSTED_INPUT,
        name: "FfiUntrustedInput",
        cwe: 20,
        security_severity: "8.1",
        level: "error",
        precision: "medium",
        short: "Untrusted data passed to a dangerous Go package",
        full: "Data from an HTTP request or from the page is an argument of a Go FFI call into \
               a package that runs commands, opens files, runs SQL, renders templates or makes \
               HTTP requests. Sky's checks stop at the FFI boundary.",
        help: "Use the Sky stdlib for this job, where the rules of this analysis apply. If you \
               need the Go package, check the value against a fixed list or a strict pattern \
               in Sky before the call.",
    },
    Rule {
        id: SECRET_IN_LOG,
        name: "SecretInLog",
        cwe: 532,
        security_severity: "7.5",
        level: "error",
        precision: "high",
        short: "A revealed secret is logged",
        full: "The text of a `Secret`, taken out with `Secret.reveal`, reaches a Std.Log call. \
               Logs are kept and shared, so the secret leaks.",
        help: "Log the `Secret` value itself, which prints as `<redacted>`, or log a fact about \
               it (its length, a key id). Call `Secret.reveal` only where the secret is used.",
    },
    Rule {
        id: HARDCODED_SECRET,
        name: "HardCodedSecret",
        cwe: 798,
        security_severity: "7.5",
        level: "error",
        precision: "high",
        short: "A secret is written in the source",
        full: "A string literal is made into a `Secret` (`Secret.fromString \"…\"`), or a \
               literal has the shape of a cloud key, an access token or a private key. Anyone \
               who can read the repository can read it.",
        help: "Read the secret at run time with `Secret.fromEnv \"NAME\"` or from a secret \
               store, and remove the literal from the history of the repository. Rotate the \
               secret: treat it as leaked.",
    },
];

/// The rule with this id.
pub fn rule(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.id == id)
}

/// When a sink fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Whenever the argument carries untrusted data.
    Always,
    /// `Process.run cmd args`: the argument list, only when `cmd` is a shell
    /// literal (`sh`, `bash`, …).
    ShellLiteralAt(usize),
    /// `Process.withArgs args cmd`: only when `cmd` is `Process.command`
    /// applied to a shell literal.
    ShellCommandAt(usize),
    /// Unless the argument starts with a literal path on this site
    /// (`"/notes?id=" ++ id`).
    NotLocalPath,
    /// Whenever the argument carries untrusted data, even in a definition
    /// that references `Http.publicOnly` or a program with
    /// `App.withPublicEgress` (`Origin.fromEnv`: a public host in another
    /// variable is still the wrong host).
    EvenWhenPublicOnly,
}

/// A field of a record whose shape the analysis recognises: data in `field`
/// of a record literal or a record update of that shape reaches the sink.
/// `{ req | url = x }` and a hand-written `HttpRequest` record would
/// otherwise step around the `Http.defaultRequest` / `withUrl` sinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordSink {
    pub rule: &'static str,
    /// The fields the record must have (the shape of the stdlib alias).
    pub shape: &'static [&'static str],
    /// The type the shape belongs to, for the message.
    pub type_name: &'static str,
    pub field: &'static str,
    pub what: &'static str,
    /// Also a record of an open row type that has `field`
    /// (`setUrl u r = { r | url = u }`): the helper may be given an
    /// `HttpRequest`, and its own type cannot say so.
    pub open_rows: bool,
}

/// The shipped record sinks.
pub const RECORD_SINKS: &[RecordSink] = &[
    RecordSink {
        rule: SSRF,
        shape: &["method", "url", "headers", "egress", "followRedirects"],
        type_name: "Http.HttpRequest",
        field: "url",
        what: "the `url` field",
        open_rows: true,
    },
    RecordSink {
        rule: SSRF,
        shape: &["url", "headers", "timeout", "pingInterval"],
        type_name: "WebSocket.WebSocketCfg",
        field: "url",
        what: "the `url` field",
        open_rows: false,
    },
];

/// A dangerous call: argument `arg` (0-based) of `module.name`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sink {
    pub rule: &'static str,
    pub module: &'static str,
    pub name: &'static str,
    pub arg: usize,
    pub when: When,
    /// The words the message uses for the argument.
    pub what: &'static str,
}

const fn sink(
    rule: &'static str,
    module: &'static str,
    name: &'static str,
    arg: usize,
    what: &'static str,
) -> Sink {
    Sink {
        rule,
        module,
        name,
        arg,
        when: When::Always,
        what,
    }
}

/// The programs that read an argument as a script: shells and script
/// interpreters (`sh -c`, `python3 -c`, `node -e`). Compared by the base
/// name of the program, so `/usr/local/bin/bash` is `bash`.
pub const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "fish",
    "csh",
    "tcsh",
    "env",
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
    "python",
    "python3",
    "node",
    "perl",
    "ruby",
    "php",
    "lua",
    "deno",
    "bun",
    "osascript",
];

/// The stdlib sinks.
pub const SINKS: &[Sink] = &[
    // SQL text. The parameter lists are bound, so they are not sinks.
    sink(SQL_INJECTION, "Std.Db", "exec", 1, "the SQL text"),
    sink(SQL_INJECTION, "Std.Db", "execRaw", 1, "the SQL text"),
    sink(SQL_INJECTION, "Std.Db", "query", 1, "the SQL text"),
    sink(SQL_INJECTION, "Std.Db", "queryDecode", 1, "the SQL text"),
    sink(
        SQL_INJECTION,
        "Std.Db",
        "unsafeFindWhere",
        2,
        "the WHERE text",
    ),
    // Processes.
    sink(
        COMMAND_INJECTION,
        "Sky.Core.Process",
        "run",
        0,
        "the program name",
    ),
    Sink {
        rule: COMMAND_INJECTION,
        module: "Sky.Core.Process",
        name: "run",
        arg: 1,
        when: When::ShellLiteralAt(0),
        what: "a shell argument",
    },
    sink(
        COMMAND_INJECTION,
        "Sky.Core.Process",
        "command",
        0,
        "the program name",
    ),
    Sink {
        rule: COMMAND_INJECTION,
        module: "Sky.Core.Process",
        name: "withArgs",
        arg: 0,
        when: When::ShellCommandAt(1),
        what: "a shell argument",
    },
    // Files.
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "readFile",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "readFileLimit",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "readFileBytes",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "writeFile",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "writeBytes",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "writeFileWithMode",
        1,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "writeAtomic",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "append",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "remove",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "mkdirAll",
        0,
        "the folder path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "readDir",
        0,
        "the folder path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "copy",
        0,
        "the source path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "copy",
        1,
        "the target path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "rename",
        0,
        "the source path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "rename",
        1,
        "the target path",
    ),
    sink(PATH_TRAVERSAL, "Sky.Core.File", "chmod", 1, "the file path"),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "exists",
        0,
        "the file path",
    ),
    sink(PATH_TRAVERSAL, "Sky.Core.File", "isDir", 0, "the file path"),
    sink(PATH_TRAVERSAL, "Sky.Core.File", "stat", 0, "the file path"),
    sink(PATH_TRAVERSAL, "Sky.Core.File", "lstat", 0, "the file path"),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "realPath",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "readLink",
        0,
        "the file path",
    ),
    sink(PATH_TRAVERSAL, "Sky.Core.File", "fsync", 0, "the file path"),
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.File",
        "linkCount",
        0,
        "the file path",
    ),
    // Other stdlib calls that read a file by its path.
    sink(
        PATH_TRAVERSAL,
        "Std.Csv",
        "parseStreamFromFile",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Config",
        "loadFromFile",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Image.Canvas",
        "loadFont",
        0,
        "the font path",
    ),
    // A builder whose value a later call opens: the path is given here.
    sink(
        PATH_TRAVERSAL,
        "Std.Audit",
        "jsonLines",
        0,
        "the audit log path",
    ),
    // The AI artefact store joins a key onto its folder (`Store.localPath`)
    // without refusing `..`; the training runs and the registry take a
    // folder or a name the same way.
    sink(PATH_TRAVERSAL, "Std.Ai.Store", "putAt", 1, "the object key"),
    sink(PATH_TRAVERSAL, "Std.Ai.Store", "putIf", 1, "the object key"),
    sink(PATH_TRAVERSAL, "Std.Ai.Store", "getAt", 1, "the object key"),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Store",
        "getObject",
        1,
        "the object key",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Store",
        "fetch",
        1,
        "the blob digest",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Store",
        "fetchAt",
        1,
        "the object key",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Store",
        "deletePrefix",
        1,
        "the key prefix",
    ),
    sink(PATH_TRAVERSAL, "Std.Ai.Store", "list", 1, "the key prefix"),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Train",
        "resumeAt",
        0,
        "the run folder",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Train",
        "exportAt",
        0,
        "the run folder",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Train",
        "cancelAt",
        0,
        "the run folder",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Train",
        "progressAt",
        0,
        "the run folder",
    ),
    sink(PATH_TRAVERSAL, "Std.Ai.Train", "runs", 0, "the runs folder"),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Registry",
        "readPointer",
        1,
        "the model name",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Registry",
        "readManifest",
        1,
        "the model name",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Dataset",
        "load",
        1,
        "the version digest",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Dataset",
        "loadJson",
        1,
        "the version digest",
    ),
    // The working folder of a child process.
    sink(
        PATH_TRAVERSAL,
        "Sky.Core.Process",
        "withCwd",
        0,
        "the working folder",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Dataset",
        "fromJsonLines",
        0,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Dataset",
        "fromJsonl",
        1,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Dataset",
        "fromCsv",
        1,
        "the file path",
    ),
    sink(
        PATH_TRAVERSAL,
        "Std.Ai.Dataset",
        "writeJsonl",
        0,
        "the file path",
    ),
    // Outbound HTTP.
    sink(SSRF, "Sky.Core.Http", "get", 0, "the URL"),
    sink(SSRF, "Sky.Core.Http", "post", 0, "the URL"),
    sink(SSRF, "Sky.Core.Http", "defaultRequest", 0, "the URL"),
    sink(SSRF, "Sky.Core.Http", "withUrl", 0, "the URL"),
    sink(SSRF, "Sky.Core.WebSocket", "defaultCfg", 0, "the URL"),
    sink(SSRF, "Sky.Core.WebSocket", "connect", 0, "the URL"),
    // The positional constructors of the request records
    // (`Http.HttpRequest "GET" url …`, `WebSocket.WebSocketCfg url …`).
    sink(SSRF, "Sky.Core.Http", "HttpRequest", 1, "the URL"),
    sink(SSRF, "Sky.Core.WebSocket", "WebSocketCfg", 0, "the URL"),
    Sink {
        rule: SSRF,
        module: "Sky.Core.Http.Origin",
        name: "fromEnvOr",
        arg: 0,
        when: When::EvenWhenPublicOnly,
        what: "the name of the variable that holds the origin",
    },
    // The host of an `Http.atOrigin` request: data must not choose the variable.
    Sink {
        rule: SSRF,
        module: "Sky.Core.Http.Origin",
        name: "fromEnv",
        arg: 0,
        when: When::EvenWhenPublicOnly,
        what: "the name of the variable that holds the origin",
    },
    // Raw HTML.
    sink(XSS, "Std.Html", "raw", 0, "the raw HTML"),
    sink(XSS, "Sky.Http.Server", "html", 0, "the HTML body"),
    // Redirects.
    Sink {
        rule: OPEN_REDIRECT,
        module: "Sky.Http.Server",
        name: "redirect",
        arg: 0,
        when: When::NotLocalPath,
        what: "the redirect target",
    },
    // Logs. These take only a revealed secret (see `accepts`).
    sink(SECRET_IN_LOG, "Std.Log", "println", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "debug", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "info", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "warn", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "error", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "debugWith", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "infoWith", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "warnWith", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "errorWith", 0, "the log message"),
    sink(SECRET_IN_LOG, "Std.Log", "debugWith", 1, "the log fields"),
    sink(SECRET_IN_LOG, "Std.Log", "infoWith", 1, "the log fields"),
    sink(SECRET_IN_LOG, "Std.Log", "warnWith", 1, "the log fields"),
    sink(SECRET_IN_LOG, "Std.Log", "errorWith", 1, "the log fields"),
    // Standard output and error are the log of a container.
    sink(
        SECRET_IN_LOG,
        "Sky.Core.Io",
        "writeStdout",
        0,
        "standard output",
    ),
    sink(
        SECRET_IN_LOG,
        "Sky.Core.Io",
        "writeStderr",
        0,
        "standard error",
    ),
];

/// Calls whose result is safe whatever their input.
pub const SANITISERS: &[(&str, &str)] = &[
    ("Sky.Core.Path", "safeJoin"),
    ("Sky.Core.File", "resolveWithin"),
    ("Sky.Core.String", "htmlEscape"),
    ("Std.Html", "escapeHtml"),
    ("Std.Html", "escapeAttr"),
];

/// One-way digests. Their result is not the text of a secret, so a digest of
/// a revealed secret in a log (`String.left 8 (Crypto.sha256 (Secret.reveal
/// t))`) is not `sky/secret-in-log`. Untrusted data stays untrusted through
/// them. An encryption, an encoding (`Encoding.base64Encode`) or a slice of
/// the text is not a digest: the secret can be read back from it.
pub const DIGESTS: &[(&str, &str)] = &[
    ("Sky.Core.Crypto", "sha256"),
    ("Sky.Core.Crypto", "sha512"),
    ("Sky.Core.Crypto", "sha1"),
    ("Sky.Core.Crypto", "md5"),
    ("Sky.Core.Crypto", "legacySha1"),
    ("Sky.Core.Crypto", "legacyMd5"),
];

/// `(module, function, argument)`: an argument whose secret text is not in
/// the result. Untrusted data there stays in the result, and the argument
/// still reaches every sink of the call.
///
/// * `String.replace old new s`: every `old` is gone from the result (a
///   mask). Untrusted `old` still chooses what is removed.
/// * `Crypto.hmacSha256 key message` (and `hmacSha512`): the MAC is a
///   one-way digest of the key. The message is not dropped: a MAC under a
///   known key is a test for the message, so a revealed secret there stays
///   a secret.
pub const SECRET_FREE_ARGS: &[(&str, &str, usize)] = &[
    ("Sky.Core.String", "replace", 0),
    ("Sky.Core.Crypto", "hmacSha256", 0),
    ("Sky.Core.Crypto", "hmacSha512", 0),
];

/// `f init collection` folds, with the arity of `f`: the result is `init`
/// or a result of `f`. The collection reaches the result only through `f`,
/// as its element parameters; the last parameter of `f` is the
/// accumulator.
pub const FOLDS: &[(&str, &str, usize)] = &[
    ("Sky.Core.List", "foldl", 2),
    ("Sky.Core.List", "foldr", 2),
    ("Sky.Core.Dict", "foldl", 3),
    ("Sky.Core.Array", "foldl", 2),
    ("Sky.Core.Array", "foldr", 2),
];

/// Stdlib modules whose functions are generic in the element they hold, so
/// a result keeps the shape (tuple parts, record fields) of its data. A
/// call of any other stdlib function may return a part of a record, so its
/// result and the values its function arguments get are flat. The bare
/// name is the kernel form.
const SHAPE_KEEPING_MODULES: &[&str] = &[
    "Sky.Core.Task",
    "Sky.Core.Maybe",
    "Sky.Core.Result",
    "Sky.Core.List",
    "Sky.Core.Array",
    "Sky.Core.Dict",
    "Sky.Core.Set",
    "Sky.Core.Tuple",
];

/// Whether a call of stdlib module `module` keeps the shape of its data.
pub fn keeps_shape(module: &str) -> bool {
    SHAPE_KEEPING_MODULES
        .iter()
        .any(|m| *m == module || m.rsplit('.').next() == Some(module))
}

/// The interpreters of [`SHELLS`] that read a first argument that is not a
/// flag as the path of a script file (`node tools/convert.js input`): with a
/// fixed first argument (a literal or a constant), the rest is argv to that
/// script, not code. `env`, `cmd`, `powershell`, `deno`, `bun` and
/// `osascript` are not here: their first argument can be another program, a
/// command or a subcommand that runs code.
pub const SCRIPT_FILE_INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "mksh", "fish", "csh", "tcsh", "python", "python3", "node",
    "perl", "ruby", "php", "lua",
];

/// Builders that close `sky/ssrf` for every outbound request: the public-only
/// check (`withPublicEgress`) and strict mode (`withOriginsOnly`, v0.35.8,
/// which refuses every request not built with `Http.atOrigin`). When the
/// program references one, `sky/ssrf` does not fire.
pub const PUBLIC_EGRESS: &[(&str, &str)] = &[
    ("Std.App", "withPublicEgress"),
    ("Std.Live", "withPublicEgress"),
    ("Sky.Http.Server", "withPublicEgress"),
    ("Std.App", "withOriginsOnly"),
    ("Std.Live", "withOriginsOnly"),
    ("Sky.Http.Server", "withOriginsOnly"),
];

/// `Http.publicOnly`: in the same definition as the sink, `sky/ssrf` does not
/// fire.
pub const PUBLIC_ONLY: (&str, &str) = ("Sky.Core.Http", "publicOnly");

/// `Secret.reveal`: its result is a secret.
pub const REVEAL: (&str, &str) = ("Sky.Core.Secret", "reveal");

/// `Secret.fromString`: a literal argument is a hard-coded secret.
pub const SECRET_FROM_STRING: (&str, &str) = ("Sky.Core.Secret", "fromString");

/// Go packages (import path) whose FFI calls are dangerous with untrusted
/// input.
pub const FFI_PACKAGES: &[&str] = &[
    "os",
    "os/exec",
    "syscall",
    "database/sql",
    "html/template",
    "text/template",
    "net/http",
    "plugin",
    "unsafe",
];

/// Stdlib modules whose calls take a message constructor that the page
/// fills in (`Ui.onInput SetName`).
pub const PAGE_MODULE_PREFIXES: &[&str] = &["Std.Ui", "Std.Html", "Std.Live", "Std.App", "Std.Spa"];

/// The analysis inputs. `Catalogue::default()` is the shipped set.
#[derive(Clone, Debug)]
pub struct Catalogue {
    pub sinks: Vec<Sink>,
    pub record_sinks: Vec<RecordSink>,
    pub sanitisers: Vec<(&'static str, &'static str)>,
    /// One-way digests: their result is not the text of a secret.
    pub digests: Vec<(&'static str, &'static str)>,
    /// Arguments whose secret text is not in the result.
    pub secret_free_args: Vec<(&'static str, &'static str, usize)>,
    pub ffi_packages: Vec<&'static str>,
    /// Report hard-coded secrets.
    pub hardcoded_secrets: bool,
}

impl Default for Catalogue {
    fn default() -> Self {
        Catalogue {
            sinks: SINKS.to_vec(),
            record_sinks: RECORD_SINKS.to_vec(),
            sanitisers: SANITISERS.to_vec(),
            digests: DIGESTS.to_vec(),
            secret_free_args: SECRET_FREE_ARGS.to_vec(),
            ffi_packages: FFI_PACKAGES.to_vec(),
            hardcoded_secrets: true,
        }
    }
}

impl Catalogue {
    /// The catalogue with every entry of `rule` removed. For the mutation
    /// test: the rule's true positives must then disappear.
    pub fn without(mut self, rule: &str) -> Self {
        self.sinks.retain(|s| s.rule != rule);
        self.record_sinks.retain(|s| s.rule != rule);
        if rule == FFI_UNTRUSTED_INPUT {
            self.ffi_packages.clear();
        }
        if rule == HARDCODED_SECRET {
            self.hardcoded_secrets = false;
        }
        self
    }
}

/// Whether a stdlib reference `(module, name)` is the entry `(m, n)`. A
/// kernel reference carries only the last segment of its module (`Maybe`,
/// `Db`), so that matches too.
pub fn same(module: &str, name: &str, m: &str, n: &str) -> bool {
    name == n && (module == m || m.rsplit('.').next() == Some(module))
}

/// The FFI package key, for matching `Os.Exec`, `os/exec` and `os_exec` the
/// same way.
pub fn package_key(p: &str) -> String {
    p.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
