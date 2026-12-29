package rt

import (
	"strings"
	"testing"
)

// #505: a TOML array of tables (`[[item]]`) decodes with Config.list, like
// any other array. The TOML reader hands it over as []map[string]any.
func TestConfigListReadsTomlArrayOfTables(t *testing.T) {
	const src = "[[item]]\nname = \"a\"\n\n[[item]]\nname = \"b\"\n"
	dec := Config_field("item", Config_list(Config_field("name", Config_string())))
	r := Config_decodeToml(src, dec).(SkyResult[any, any])
	if r.Tag != 0 {
		t.Fatalf("an array of tables must decode as a list: %+v", r)
	}
	got := AsList(r.OkValue)
	if len(got) != 2 || got[0] != "a" || got[1] != "b" {
		t.Fatalf("items = %v, want [a b] in file order", got)
	}
	// A nested array of tables (inside a table) decodes too.
	const nested = "[shop]\n[[shop.item]]\nname = \"x\"\n"
	n := Config_decodeToml(nested, Config_at([]any{"shop", "item"}, Config_list(Config_field("name", Config_string())))).(SkyResult[any, any])
	if n.Tag != 0 || len(AsList(n.OkValue)) != 1 {
		t.Fatalf("a nested array of tables must decode: %+v", n)
	}
}

func cfgMaybe(t *testing.T, label string, r any) (SkyMaybe[any], bool) {
	t.Helper()
	rr := r.(SkyResult[any, any])
	if rr.Tag != 0 {
		return SkyMaybe[any]{}, false
	}
	return rr.OkValue.(SkyMaybe[any]), true
}

// #506: Config.nullable gives Nothing only for a missing (or null) value. A
// present value its decoder refuses is an Err naming the key, as
// Json.Decode.Pipeline.optional since v0.27.12.
func TestConfigNullableOnlyAbsentIsNothing(t *testing.T) {
	port := Config_nullable(Config_field("port", Config_int()))

	if m, ok := cfgMaybe(t, "missing", Config_decodeToml("host = \"h\"\n", port)); !ok || m.Tag != 1 {
		t.Fatalf("a missing key must be Ok Nothing: %+v", m)
	}
	if m, ok := cfgMaybe(t, "present", Config_decodeToml("port = 8080\n", port)); !ok || m.Tag != 0 || m.JustValue != 8080 {
		t.Fatalf("a present key must be Ok (Just 8080): %+v", m)
	}
	if m, ok := cfgMaybe(t, "null", Config_decodeJson(`{"port":null}`, port)); !ok || m.Tag != 1 {
		t.Fatalf("a null value must be Ok Nothing: %+v", m)
	}
	bad := Config_decodeToml("port = \"eighty\"\n", port).(SkyResult[any, any])
	if bad.Tag == 0 {
		t.Fatalf("a present value the decoder refuses must be an Err, got %+v", bad)
	}
	if !strings.Contains(errMsg(bad), "port") {
		t.Fatalf("the Err must name the key: %q", errMsg(bad))
	}

	// A present table whose inner key is missing is a value that does not
	// decode, not an absent one.
	db := Config_nullable(Config_field("db", Config_field("host", Config_string())))
	if m, ok := cfgMaybe(t, "db missing", Config_decodeToml("x = 1\n", db)); !ok || m.Tag != 1 {
		t.Fatalf("a missing table must be Ok Nothing: %+v", m)
	}
	inner := Config_decodeToml("[db]\nport = 1\n", db).(SkyResult[any, any])
	if inner.Tag == 0 || !strings.Contains(errMsg(inner), "host") {
		t.Fatalf("a present table with a missing inner key must be an Err naming it: %+v", inner)
	}

	// Through `at`, and through `map`, absence is still Nothing.
	at := Config_nullable(Config_at([]any{"db", "host"}, Config_string()))
	if m, ok := cfgMaybe(t, "at missing", Config_decodeToml("x = 1\n", at)); !ok || m.Tag != 1 {
		t.Fatalf("a missing path must be Ok Nothing: %+v", m)
	}
	if r := Config_decodeToml("[db]\nhost = 3\n", at).(SkyResult[any, any]); r.Tag == 0 {
		t.Fatalf("a present path of the wrong type must be an Err: %+v", r)
	}
	mapped := Config_nullable(Config_map(func(v any) any { return v }, Config_field("port", Config_int())))
	if m, ok := cfgMaybe(t, "map missing", Config_decodeToml("x = 1\n", mapped)); !ok || m.Tag != 1 {
		t.Fatalf("map over a missing key must be Ok Nothing: %+v", m)
	}
	if r := Config_decodeToml("port = true\n", mapped).(SkyResult[any, any]); r.Tag == 0 {
		t.Fatalf("map over a bad value must be an Err: %+v", r)
	}
}

// A wrapped refusal carries the inner Error's message, not the printed ADT.
func TestConfigWrappedErrorsReadPlainly(t *testing.T) {
	r := Config_decodeToml("xs = [1, \"a\"]\n", Config_field("xs", Config_list(Config_int()))).(SkyResult[any, any])
	if r.Tag == 0 {
		t.Fatalf("a bad element must be an Err")
	}
	msg := skyErrorMessage(r.ErrValue)
	if strings.Contains(msg, "{") || !strings.Contains(msg, "xs") || !strings.Contains(msg, "[1]") {
		t.Fatalf("message = %q, want the key, the index and the inner message only", msg)
	}
}

// Keys read at the decoder's own level through andThen are its own keys: a
// missing one is absent. A bad value of one of them is still an Err.
func TestConfigNullableThroughAndThen(t *testing.T) {
	pair := Config_nullable(Config_andThen(func(a any) any {
		return Config_map(func(b any) any { return SkyTuple2{V0: a, V1: b} }, Config_field("b", Config_int()))
	}, Config_field("a", Config_int())))
	if m, ok := cfgMaybe(t, "b missing", Config_decodeToml("a = 1\n", pair)); !ok || m.Tag != 1 {
		t.Fatalf("a missing key at the decoder's level must be Ok Nothing: %+v", m)
	}
	if r := Config_decodeToml("a = 1\nb = \"x\"\n", pair).(SkyResult[any, any]); r.Tag == 0 || !strings.Contains(errMsg(r), "b") {
		t.Fatalf("a bad value must be an Err naming its key: %+v", r)
	}
}

// A YAML key with no value (`port:`) is null: nullable reads it as absent,
// as on main, while a plain field still refuses it naming the key.
func TestConfigNullableYamlEmptyValue(t *testing.T) {
	port := Config_nullable(Config_field("port", Config_int()))
	if m, ok := cfgMaybe(t, "yaml null", Config_decodeYaml("port:\nhost: h\n", port)); !ok || m.Tag != 1 {
		t.Fatalf("an empty YAML value must be Ok Nothing: %+v", m)
	}
	r := Config_decodeYaml("port:\n", Config_field("port", Config_int())).(SkyResult[any, any])
	if r.Tag == 0 || !strings.Contains(errMsg(r), "port") {
		t.Fatalf("a null under a plain field must be an Err naming the key: %+v", r)
	}
}
