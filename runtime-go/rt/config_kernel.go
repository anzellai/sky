// Package rt — Std.Config runtime kernels.
//
// v0.15.47 stdlib batch (#380): typed TOML/YAML/JSON decoding.
//
// Architecture: every entry point (decodeToml/Yaml/Json) parses
// the input into a generic `map[string]any` (or `[]any` /
// primitive scalar). A `Decoder a` is a Go closure
// `func(any) any` returning either Ok[a] / Err[Error]. The
// combinators (`field`, `at`, `list`, `nullable`, `map`,
// `andThen`, `succeed`, `fail`) are all standard tree-walkers.
package rt

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"sort"
	"strings"

	"github.com/BurntSushi/toml"
	"gopkg.in/yaml.v3"
)

// configDecoder is the runtime representation of `Std.Config.Decoder a`.
// A decoder takes a generic node and returns an Ok/Err Result.
type configDecoder func(node any) any // any = SkyResult[any, any]

// Config_string: Decoder String.
func Config_string() any {
	return configDecoder(func(node any) any {
		if s, ok := node.(string); ok {
			return Ok[any, any](s)
		}
		return Err[any, any](ErrDecode(fmt.Sprintf("config.string: expected string, got %T", stackShallow(node))))
	})
}

// Config_int: Decoder Int.
func Config_int() any {
	return configDecoder(func(node any) any {
		switch n := node.(type) {
		case int:
			return Ok[any, any](n)
		case int64:
			return Ok[any, any](int(n))
		case float64:
			// JSON numbers come back as float64; accept whole-number values.
			if float64(int(n)) == n {
				return Ok[any, any](int(n))
			}
			return Err[any, any](ErrDecode("config.int: non-integer float"))
		default:
			return Err[any, any](ErrDecode(fmt.Sprintf("config.int: expected int, got %T", stackShallow(node))))
		}
	})
}

// Config_float: Decoder Float.
func Config_float() any {
	return configDecoder(func(node any) any {
		switch n := node.(type) {
		case float64:
			return Ok[any, any](n)
		case int:
			return Ok[any, any](float64(n))
		case int64:
			return Ok[any, any](float64(n))
		default:
			return Err[any, any](ErrDecode(fmt.Sprintf("config.float: expected float, got %T", stackShallow(node))))
		}
	})
}

// Config_bool: Decoder Bool.
func Config_bool() any {
	return configDecoder(func(node any) any {
		if b, ok := node.(bool); ok {
			return Ok[any, any](b)
		}
		return Err[any, any](ErrDecode(fmt.Sprintf("config.bool: expected bool, got %T", stackShallow(node))))
	})
}

// Config_nullable: Decoder a -> Decoder (Maybe a).
//
// Nothing only when the value is absent: the node is null, or a `field` /
// `at` the inner decoder runs at this level (directly, or through `map` /
// `andThen`) found its key missing or null (#506). A key missing inside a
// present key's value, and a present value of the wrong shape, are the inner
// decoder's Err, as Json.Decode.Pipeline.optional since v0.27.12: a wrong
// config value is never silently treated as missing.
func Config_nullable(inner any) any {
	d := castConfigDecoder(inner)
	return configDecoder(func(node any) any {
		StackGuard()
		if node == nil {
			return Ok[any, any](makeMaybeNothing())
		}
		r := d(node)
		if cfgIsAbsent(r) {
			return Ok[any, any](makeMaybeNothing())
		}
		if cfgIsErr(r) {
			return r
		}
		return Ok[any, any](makeMaybeJust(cfgUnwrapOk(r)))
	})
}

// cfgAbsentCode marks the Err of a `field` / `at` whose key is missing
// (MissingKey) or null (NullValue). It is a domain failure (domain
// "config"), so Sky code can read it with Error.domain too. Only a field /
// at at the decoder's own level keeps the code: an absence found while
// decoding a PRESENT key's value is re-wrapped by cfgPresent as a plain
// Decode error, so `nullable` cannot mistake it for an absent value.
const (
	cfgCodeMissingKey = "MissingKey"
	cfgCodeNullValue  = "NullValue"
)

func cfgAbsent(code, key, msg string) any {
	return Err[any, any](ErrDomain(3, msg, DomainFailure{
		Domain:       "config",
		Code:         code,
		RetryAfterMs: -1,
		Attrs:        [][2]string{{"key", key}},
	}))
}

func cfgIsAbsent(r any) bool {
	rr, ok := r.(SkyResult[any, any])
	if !ok || rr.Tag != 1 {
		return false
	}
	f, ok := DomainOf(rr.ErrValue)
	return ok && f.Domain == "config" && (f.Code == cfgCodeMissingKey || f.Code == cfgCodeNullValue)
}

// cfgPresent runs d on the value of the present key `where`. A null value
// the decoder refuses is NullValue (absent); any other Err is a plain
// Decode error naming the key, so an absence deeper inside a present value
// is never read as the absence of this one, and every refusal says which
// key it was.
func cfgPresent(where string, d configDecoder, child any) any {
	r := d(child)
	if !cfgIsErr(r) {
		return r
	}
	if child == nil {
		return cfgAbsent(cfgCodeNullValue, where, "config.field: null value at "+where)
	}
	return Err[any, any](ErrDecode("config.field " + where + ": " + errMsg(r)))
}

// Config_field: String -> Decoder a -> Decoder a.
func Config_field(nameArg, inner any) any {
	name := fmt.Sprintf("%v", stackShallow(nameArg))
	d := castConfigDecoder(inner)
	return configDecoder(func(node any) any {
		StackGuard()
		m, ok := nodeAsMap(node)
		if !ok {
			return Err[any, any](ErrDecode("config.field: expected object at " + name))
		}
		child, ok := m[name]
		if !ok {
			return cfgAbsent(cfgCodeMissingKey, name, "config.field: missing key "+name)
		}
		return cfgPresent(name, d, child)
	})
}

// Config_at: List String -> Decoder a -> Decoder a.
func Config_at(pathArg, inner any) any {
	pathItems := AsList(pathArg)
	pathStrs := make([]string, len(pathItems))
	for i, it := range pathItems {
		pathStrs[i] = fmt.Sprintf("%v", stackShallow(it))
	}
	d := castConfigDecoder(inner)
	return configDecoder(func(node any) any {
		StackGuard()
		cur := node
		for _, k := range pathStrs {
			m, ok := nodeAsMap(cur)
			if !ok {
				return Err[any, any](ErrDecode("config.at: expected object at " + strings.Join(pathStrs, ".")))
			}
			child, ok := m[k]
			if !ok {
				return cfgAbsent(cfgCodeMissingKey, k, "config.at: missing key "+k)
			}
			cur = child
		}
		return cfgPresent(strings.Join(pathStrs, "."), d, cur)
	})
}

// Config_list: Decoder a -> Decoder (List a).
func Config_list(inner any) any {
	d := castConfigDecoder(inner)
	return configDecoder(func(node any) any {
		StackGuard()
		items, ok := nodeAsSlice(node)
		if !ok {
			return Err[any, any](ErrDecode("config.list: expected array"))
		}
		out := make([]any, 0, len(items))
		for i, it := range items {
			r := d(it)
			if cfgIsErr(r) {
				return Err[any, any](ErrDecode(fmt.Sprintf("config.list[%d]: %v", i, errMsg(r))))
			}
			out = append(out, cfgUnwrapOk(r))
		}
		return Ok[any, any](out)
	})
}

// configTableEntries runs inner on each member of a table (a TOML table, a
// YAML mapping, a JSON object), in byte-wise key order, as
// jsonObjectEntries does for Json.Decode.dict / keyValuePairs. The first
// failing member, in that order, is the Err and names its key.
func configTableEntries(what string, inner any, node any) ([]string, []any, any) {
	StackGuard()
	m, ok := nodeAsMap(node)
	if !ok {
		return nil, nil, Err[any, any](ErrDecode("config." + what + ": expected a table"))
	}
	d := castConfigDecoder(inner)
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	vals := make([]any, len(keys))
	for i, k := range keys {
		r := d(m[k])
		if cfgIsErr(r) {
			return nil, nil, Err[any, any](ErrDecode(fmt.Sprintf("config.%s[%q]: %v", what, k, errMsg(r))))
		}
		vals[i] = cfgUnwrapOk(r)
	}
	return keys, vals, nil
}

// Config_keyValuePairs: Decoder a -> Decoder (List ( String, a )).
func Config_keyValuePairs(inner any) any {
	return configDecoder(func(node any) any {
		StackGuard()
		keys, vals, errR := configTableEntries("keyValuePairs", inner, node)
		if errR != nil {
			return errR
		}
		out := make([]any, len(keys))
		for i, k := range keys {
			out[i] = SkyTuple2{V0: k, V1: vals[i]}
		}
		return Ok[any, any](out)
	})
}

// Config_dict: Decoder a -> Decoder (Dict String a).
func Config_dict(inner any) any {
	return configDecoder(func(node any) any {
		StackGuard()
		keys, vals, errR := configTableEntries("dict", inner, node)
		if errR != nil {
			return errR
		}
		pairs := make([]any, len(keys))
		for i, k := range keys {
			pairs[i] = SkyTuple2{V0: k, V1: vals[i]}
		}
		return Ok[any, any](Dict_fromList(pairs))
	})
}

// Config_succeed: a -> Decoder a.
func Config_succeed(v any) any {
	return configDecoder(func(_ any) any {
		return Ok[any, any](v)
	})
}

// Config_fail: String -> Decoder a.
func Config_fail(msgArg any) any {
	msg := fmt.Sprintf("%v", stackShallow(msgArg))
	return configDecoder(func(_ any) any {
		return Err[any, any](ErrDecode(msg))
	})
}

// Config_map: (a -> b) -> Decoder a -> Decoder b.
func Config_map(fn, inner any) any {
	d := castConfigDecoder(inner)
	return configDecoder(func(node any) any {
		StackGuard()
		r := d(node)
		if cfgIsErr(r) {
			return r
		}
		v := cfgUnwrapOk(r)
		mapped := SkyCall(fn, v)
		return Ok[any, any](mapped)
	})
}

// Config_andThen: (a -> Decoder b) -> Decoder a -> Decoder b.
func Config_andThen(fn, inner any) any {
	d := castConfigDecoder(inner)
	return configDecoder(func(node any) any {
		StackGuard()
		r := d(node)
		if cfgIsErr(r) {
			return r
		}
		v := cfgUnwrapOk(r)
		next := SkyCall(fn, v)
		nd := castConfigDecoder(next)
		return nd(node)
	})
}

// ──────────────────── Entry points ────────────────────

// Config_decodeToml: String -> Decoder a -> Result Error a.
func Config_decodeToml(srcArg, decArg any) any {
	StackGuard()
	src := fmt.Sprintf("%v", stackShallow(srcArg))
	var node any
	if _, err := toml.Decode(src, &node); err != nil {
		return Err[any, any](ErrDecode("config.decodeToml: " + err.Error()))
	}
	node = normaliseConfigNode(node)
	d := castConfigDecoder(decArg)
	return d(node)
}

// Config_decodeYaml: String -> Decoder a -> Result Error a.
func Config_decodeYaml(srcArg, decArg any) any {
	StackGuard()
	src := fmt.Sprintf("%v", stackShallow(srcArg))
	var node any
	if err := yaml.Unmarshal([]byte(src), &node); err != nil {
		return Err[any, any](ErrDecode("config.decodeYaml: " + err.Error()))
	}
	node = normaliseConfigNode(node)
	d := castConfigDecoder(decArg)
	return d(node)
}

// Config_decodeJson: String -> Decoder a -> Result Error a.
func Config_decodeJson(srcArg, decArg any) any {
	StackGuard()
	src := fmt.Sprintf("%v", stackShallow(srcArg))
	var node any
	if err := json.Unmarshal([]byte(src), &node); err != nil {
		return Err[any, any](ErrDecode("config.decodeJson: " + err.Error()))
	}
	node = normaliseConfigNode(node)
	d := castConfigDecoder(decArg)
	return d(node)
}

// Config_loadFromFile: String -> Decoder a -> Task Error a.
//
// Dispatches by extension: .toml / .yaml / .yml / .json.
func Config_loadFromFile(pathArg, decArg any) any {
	path := fmt.Sprintf("%v", stackShallow(pathArg))
	return func() any {
		raw, err := os.ReadFile(path) // #nosec G304 -- a path the Sky program or the project named on purpose
		if err != nil {
			return Err[any, any](ErrInvalidInput("config.loadFromFile: " + err.Error()))
		}
		lower := strings.ToLower(path)
		switch {
		case strings.HasSuffix(lower, ".toml"):
			return Config_decodeToml(string(raw), decArg)
		case strings.HasSuffix(lower, ".yaml"), strings.HasSuffix(lower, ".yml"):
			return Config_decodeYaml(string(raw), decArg)
		case strings.HasSuffix(lower, ".json"):
			return Config_decodeJson(string(raw), decArg)
		default:
			return Err[any, any](ErrInvalidInput("config.loadFromFile: unknown extension " + path))
		}
	}
}

// ──────────────────── helpers ────────────────────

func castConfigDecoder(v any) configDecoder {
	if d, ok := v.(configDecoder); ok {
		return d
	}
	// User got the decoder via Ffi.kernel and it might have travelled
	// through generic any-pipelines. Re-wrap a function-shaped value.
	if fn, ok := v.(func(any) any); ok {
		return configDecoder(fn)
	}
	// A TYPED Sky decoder closure lowers with a concrete return type
	// (`func(any) SkyResult[Error, a]`), so the `func(any) any` assertion
	// above misses it — apply via sky_call (reflect-based, the canonical way
	// to invoke any Sky function value) rather than degrading to an error
	// decoder. Same root cause as the historical Db.withTransaction "body is
	// not a function" defect: a kernel must never raw-assert a Sky callback
	// to a Go func type.
	if reflect.ValueOf(v).Kind() == reflect.Func {
		return configDecoder(func(arg any) any { return sky_call(v, arg) })
	}
	return configDecoder(func(_ any) any {
		return Err[any, any](ErrDecode(fmt.Sprintf("config: not a decoder (%T)", stackShallow(v))))
	})
}

func nodeAsMap(v any) (map[string]any, bool) {
	switch m := v.(type) {
	case map[string]any:
		return m, true
	case map[any]any:
		out := make(map[string]any, len(m))
		for k, vv := range m {
			out[fmt.Sprintf("%v", stackShallow(k))] = vv
		}
		return out, true
	}
	return nil, false
}

func nodeAsSlice(v any) ([]any, bool) {
	switch xs := v.(type) {
	case []any:
		return xs, true
	case []map[string]any:
		// A TOML array of tables (`[[item]]`) arrives from the TOML
		// reader as []map[string]any, not []any (#505).
		out := make([]any, len(xs))
		for i, m := range xs {
			out[i] = m
		}
		return out, true
	}
	return nil, false
}

// normaliseConfigNode walks the decoded tree once, converting
// map[any]any → map[string]any (yaml.v3 returns the former for
// unstructured docs) so the decoder's `nodeAsMap` fast-path hits.
func normaliseConfigNode(v any) any {
	StackGuard()
	switch n := v.(type) {
	case map[any]any:
		out := make(map[string]any, len(n))
		for k, vv := range n {
			out[fmt.Sprintf("%v", stackShallow(k))] = normaliseConfigNode(vv)
		}
		return out
	case map[string]any:
		out := make(map[string]any, len(n))
		for k, vv := range n {
			out[k] = normaliseConfigNode(vv)
		}
		return out
	case []any:
		out := make([]any, len(n))
		for i, it := range n {
			out[i] = normaliseConfigNode(it)
		}
		return out
	case []map[string]any:
		// A TOML array of tables (`[[item]]`, #505): the TOML reader
		// gives []map[string]any, which is a list like any other array.
		out := make([]any, len(n))
		for i, it := range n {
			out[i] = normaliseConfigNode(it)
		}
		return out
	}
	return v
}

// cfgIsErr / unwrapOk / errMsg work on SkyResult[any, any].
func cfgIsErr(r any) bool {
	if rr, ok := r.(SkyResult[any, any]); ok {
		return rr.Tag == 1
	}
	return false
}

func cfgUnwrapOk(r any) any {
	if rr, ok := r.(SkyResult[any, any]); ok {
		return rr.OkValue
	}
	return r
}

func errMsg(r any) string {
	if rr, ok := r.(SkyResult[any, any]); ok {
		// The Error's own message, not the printed ADT (which read as
		// `{0 Error [3 {config.int: … {1 <nil>}}] }` inside a wrapped
		// message).
		return skyErrorMessage(rr.ErrValue)
	}
	return ""
}
