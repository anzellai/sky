//! A qualified type under an import of a stdlib module that the module does
//! not export (`Ui.Html` under `import Std.Ui as Ui`) is `[E1001]` (#349),
//! like an unknown type of a user module. v0.32.1 accepted it with a warning,
//! as a nominal type with no module that unified with ANY type of that name.
//! The message names the stdlib module that exports the type
//! (`docs/migration/v0.32.md`).

use project::front_half_errors;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(dir.pop(), "could not locate repo root");
    }
}

fn errors_for(tag: &str, import: &str, ty: &str) -> Vec<(Option<String>, String)> {
    let uniq = format!(
        "sky-unexported-type-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"unexported-type\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    let main = format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Ui as Ui exposing (Element)\n\
         {import}\n\
         import Std.Log exposing (println)\n\n\n\
         page : Element msg -> {ty}\n\
         page e =\n    Ui.layout [] e\n\n\n\
         main =\n    println \"ok\"\n"
    );
    std::fs::write(dir.join("src").join("Main.sky"), main).unwrap();
    let out = front_half_errors(&repo_root(), &dir, None);
    let _ = std::fs::remove_dir_all(&dir);
    out.into_iter().map(|r| (r.code, r.message)).collect()
}

#[test]
fn an_unexported_stdlib_type_is_e1001_and_names_the_exporting_module() {
    let es = errors_for("ui-html", "", "Ui.Html msg");
    let want = "The module `Std.Ui` does not export a type `Html`: use `Html.Html` from `Std.Html`";
    assert!(
        es.iter()
            .any(|(c, m)| c.as_deref() == Some("E1001") && m.contains(want)),
        "an [E1001] naming {want:?}: {es:?}"
    );
}

#[test]
fn the_exported_type_is_accepted() {
    let es = errors_for("html-html", "import Std.Html as Html", "Html.Html msg");
    assert!(es.is_empty(), "{es:?}");
}
