package rt

// shape_conform.go — does a runtime value have the shape a Sky type says?
// (v0.33.0 P14, the kernel shape gate.)
//
// A stdlib kernel is typed only by its Sky annotation (`length : String ->
// Int` over `Ffi.kernel "String_length"`): the checker cannot compare the
// annotation with what the Go function returns. A wrong annotation is a
// soundness bug: the checker accepts the call, the lowering narrows the
// result to the annotated Go type, and the program fails at run time or,
// worse, reads a value of another type. `xtask kernel-shape` calls each pure
// first-order kernel with generated arguments and asks conformsTo whether
// the result has the annotated shape.
//
// A shape is written in a small prefix form the gate emits:
//
//	Int  Float  String  Bool  Char  Unit  Error  Any
//	List(S)  Maybe(S)  Result(E,A)  Task(E,A)  Dict(K,V)  Tuple(S,S,…)
//
// A Dict is the persistent rt.SkyDict (or a Go map from a Go binding); its
// values are read through Dict_values.
//
// `Any` accepts every value (a type variable or a type the gate does not
// model). A Task is forced (AnyTaskRun) and its outcome checked as a Result.

import (
	"fmt"
	"reflect"
	"strings"
)

// conformsTo reports why v does not have the shape, "" when it does.
func conformsTo(v any, shape string) string {
	s, rest, err := parseShape(shape)
	if err != "" || rest != "" {
		return fmt.Sprintf("bad shape %q: %s%s", shape, err, rest)
	}
	return conformsShape(v, s, "")
}

type shapeNode struct {
	con  string
	args []shapeNode
}

func parseShape(s string) (shapeNode, string, string) {
	StackGuard()
	i := 0
	for i < len(s) && (s[i] >= 'A' && s[i] <= 'Z' || s[i] >= 'a' && s[i] <= 'z') {
		i++
	}
	if i == 0 {
		return shapeNode{}, s, "expected a name"
	}
	n := shapeNode{con: s[:i]}
	rest := s[i:]
	if !strings.HasPrefix(rest, "(") {
		return n, rest, ""
	}
	rest = rest[1:]
	for {
		a, r, err := parseShape(rest)
		if err != "" {
			return n, r, err
		}
		n.args = append(n.args, a)
		switch {
		case strings.HasPrefix(r, ","):
			rest = r[1:]
		case strings.HasPrefix(r, ")"):
			return n, r[1:], ""
		default:
			return n, r, "expected , or )"
		}
	}
}

func conformsShape(v any, s shapeNode, at string) string {
	StackGuard()
	bad := func(want string) string {
		return fmt.Sprintf("%s: want %s, got %T (%v)", orRoot(at), want, stackShallow(v), short(v))
	}
	rv := reflect.ValueOf(v)
	switch s.con {
	case "Any":
		return ""
	case "Int":
		if rv.IsValid() && rv.Kind() >= reflect.Int && rv.Kind() <= reflect.Int64 && rv.Kind() != reflect.Int32 {
			return ""
		}
		return bad("Int (a Go int)")
	case "Char":
		if rv.IsValid() && rv.Kind() == reflect.Int32 {
			return ""
		}
		return bad("Char (a Go rune)")
	case "Float":
		if rv.IsValid() && (rv.Kind() == reflect.Float64 || rv.Kind() == reflect.Float32) {
			return ""
		}
		return bad("Float (a Go float64)")
	case "String":
		if rv.IsValid() && rv.Kind() == reflect.String {
			return ""
		}
		return bad("String")
	case "Bool":
		if rv.IsValid() && rv.Kind() == reflect.Bool {
			return ""
		}
		return bad("Bool")
	case "Unit":
		if !rv.IsValid() || (rv.Kind() == reflect.Struct && rv.NumField() == 0) {
			return ""
		}
		return bad("()")
	case "Error":
		if a, ok := v.(SkyADT); ok && (a.SkyOwner == "sky:Sky.Core.Error.Error" || a.SkyName == "Error" && len(a.Fields) == 2) {
			return ""
		}
		return bad("Error")
	case "List":
		if !rv.IsValid() || rv.Kind() != reflect.Slice {
			return bad("List (a Go slice)")
		}
		for i := 0; i < rv.Len(); i++ {
			if why := conformsShape(rv.Index(i).Interface(), s.args[0], fmt.Sprintf("%s[%d]", at, i)); why != "" {
				return why
			}
		}
		return ""
	case "Maybe":
		tag, ok := field(rv, "Tag")
		just, ok2 := field(rv, "JustValue")
		if !ok || !ok2 || !strings.Contains(rv.Type().Name(), "SkyMaybe") {
			return bad("Maybe")
		}
		if tag.Int() == 0 {
			return conformsShape(just.Interface(), s.args[0], at+".Just")
		}
		return ""
	case "Result", "Task":
		if s.con == "Task" {
			v = AnyTaskRun(v)
			rv = reflect.ValueOf(v)
		}
		tag, ok := field(rv, "Tag")
		okv, ok2 := field(rv, "OkValue")
		errv, ok3 := field(rv, "ErrValue")
		if !ok || !ok2 || !ok3 || !strings.Contains(rv.Type().Name(), "SkyResult") {
			return bad(s.con)
		}
		if tag.Int() == 0 {
			return conformsShape(okv.Interface(), s.args[1], at+".Ok")
		}
		return conformsShape(errv.Interface(), s.args[0], at+".Err")
	case "Tuple":
		if !rv.IsValid() || rv.Kind() != reflect.Struct || rv.NumField() != len(s.args) {
			return bad(fmt.Sprintf("a %d-tuple", len(s.args)))
		}
		for i, a := range s.args {
			f, ok := field(rv, fmt.Sprintf("V%d", i))
			if !ok {
				return bad(fmt.Sprintf("a %d-tuple", len(s.args)))
			}
			if why := conformsShape(f.Interface(), a, fmt.Sprintf("%s.%d", at, i)); why != "" {
				return why
			}
		}
		return ""
	case "Dict":
		isDict := rv.IsValid() && (rv.Kind() == reflect.Map ||
			rv.Kind() == reflect.Struct && strings.HasPrefix(rv.Type().Name(), "SkyDict["))
		if !isDict {
			return bad("Dict")
		}
		values := reflect.ValueOf(Dict_values(v))
		if values.Kind() != reflect.Slice {
			return bad("Dict (its values are not a list)")
		}
		for i := 0; i < values.Len(); i++ {
			if why := conformsShape(values.Index(i).Interface(), s.args[1], at+"{}"); why != "" {
				return why
			}
		}
		return ""
	}
	return fmt.Sprintf("%s: unknown shape %q", orRoot(at), s.con)
}

// field reads an exported struct field, through an interface.
func field(rv reflect.Value, name string) (reflect.Value, bool) {
	for rv.IsValid() && (rv.Kind() == reflect.Interface || rv.Kind() == reflect.Pointer) {
		rv = rv.Elem()
	}
	if !rv.IsValid() || rv.Kind() != reflect.Struct {
		return reflect.Value{}, false
	}
	f := rv.FieldByName(name)
	return f, f.IsValid()
}

func orRoot(at string) string {
	if at == "" {
		return "result"
	}
	return "result" + at
}

func short(v any) string {
	s := fmt.Sprintf("%v", stackShallow(v))
	if len(s) > 80 {
		s = s[:80] + "…"
	}
	return s
}
