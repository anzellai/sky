package rt

import (
	"strings"
	"testing"
)

// #448: Std.Config.dict and keyValuePairs read a table whose keys are not
// known in advance, in byte-wise key order (as Json.Decode.dict /
// keyValuePairs), from TOML, YAML and JSON alike.
func TestConfigDictAndKeyValuePairs(t *testing.T) {
	const toml = "[commands]\ngrep = \"rg --vimgrep\"\nfiles = \"fd --type f\"\nZed = \"z\"\n"
	pairs := Config_at([]any{"commands"}, Config_keyValuePairs(Config_string()))
	r := Config_decodeToml(toml, pairs).(SkyResult[any, any])
	if r.Tag != 0 {
		t.Fatalf("keyValuePairs over a TOML table: %+v", r)
	}
	got := AsList(r.OkValue)
	want := [][2]string{{"Zed", "z"}, {"files", "fd --type f"}, {"grep", "rg --vimgrep"}}
	if len(got) != len(want) {
		t.Fatalf("pairs: %v", got)
	}
	for i, w := range want {
		p := got[i].(SkyTuple2)
		if p.V0 != w[0] || p.V1 != w[1] {
			t.Fatalf("pair %d = %v, want %v (byte-wise key order)", i, p, w)
		}
	}

	dict := Config_field("commands", Config_dict(Config_string()))
	for name, run := range map[string]func() any{
		"toml": func() any { return Config_decodeToml(toml, dict) },
		"yaml": func() any {
			return Config_decodeYaml("commands:\n  grep: rg --vimgrep\n  files: fd --type f\n  Zed: z\n", dict)
		},
		"json": func() any {
			return Config_decodeJson(`{"commands":{"grep":"rg --vimgrep","files":"fd --type f","Zed":"z"}}`, dict)
		},
	} {
		d := run().(SkyResult[any, any])
		if d.Tag != 0 {
			t.Fatalf("%s: dict: %+v", name, d)
		}
		if n := Dict_size(d.OkValue); n != 3 {
			t.Fatalf("%s: dict size %v", name, n)
		}
		g := Dict_get("grep", d.OkValue).(SkyMaybe[any])
		if g.Tag != 0 || g.JustValue != "rg --vimgrep" {
			t.Fatalf("%s: dict get grep = %+v", name, g)
		}
		keys := AsList(Dict_keys(d.OkValue))
		if len(keys) != 3 || keys[0] != "Zed" || keys[1] != "files" || keys[2] != "grep" {
			t.Fatalf("%s: dict keys %v", name, keys)
		}
	}

	// A value the inner decoder refuses names its key; a non-table is refused.
	bad := Config_decodeToml("[commands]\ngrep = 1\n", dict).(SkyResult[any, any])
	if bad.Tag == 0 || !strings.Contains(errMsg(bad), "grep") {
		t.Fatalf("a bad member must be an Err naming its key: %+v", bad)
	}
	notTable := Config_decodeToml("commands = [1, 2]\n", dict).(SkyResult[any, any])
	if notTable.Tag == 0 {
		t.Fatal("a non-table must be an Err")
	}
	// An empty table is an empty Dict / list.
	empty := Config_decodeToml("[commands]\n", pairs).(SkyResult[any, any])
	if empty.Tag != 0 || len(AsList(empty.OkValue)) != 0 {
		t.Fatalf("empty table: %+v", empty)
	}
	// Nested tables decode through an inner decoder.
	nested := Config_decodeToml("[a.x]\nport = 1\n[a.y]\nport = 2\n",
		Config_field("a", Config_dict(Config_field("port", Config_int())))).(SkyResult[any, any])
	if nested.Tag != 0 || Dict_size(nested.OkValue) != 2 {
		t.Fatalf("nested tables: %+v", nested)
	}
}
