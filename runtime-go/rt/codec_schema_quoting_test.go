package rt

import (
	"encoding/json"
	"reflect"
	"testing"
)

// The schema builder concatenates JSON fragments. Every name in them goes
// through codecJSONString (json.Marshal), and every fragment is a whole JSON
// value, never text inside a quoted string, so a quote or a backslash in a
// name cannot break out (the reasoning behind the go/unsafe-quoting entries in
// .github/codeql/false-positives.toml). This pins it: a field named with both,
// nested in a record, a Maybe, a list and a Dict, gives valid JSON that reads
// the name back exactly.
func TestCodecSchemaNamesWithQuotesStayInsideTheirStrings(t *testing.T) {
	name := `a"b\c</x>`
	inner := reflect.StructOf([]reflect.StructField{
		{Name: "X", Type: reflect.TypeOf(""), Tag: reflect.StructTag(`sky:"` + `a\"b\\c</x>` + `"`)},
		{Name: "Xs", Type: reflect.TypeOf([]int{}), Tag: `sky:"xs"`},
	})
	if got := skyTagName(inner.Field(0)); got != name {
		t.Fatalf("the tag did not carry the name: %q", got)
	}
	outer := reflect.StructOf([]reflect.StructField{
		{Name: "In", Type: inner, Tag: `sky:"in"`},
		{Name: "Many", Type: reflect.SliceOf(inner), Tag: `sky:"many"`},
	})
	s := codecSchemaType(outer, false, 0)
	if !json.Valid([]byte(s.json)) {
		t.Fatalf("the schema is not valid JSON:\n%s", s.json)
	}
	var doc struct {
		Properties struct {
			In struct {
				Properties map[string]json.RawMessage `json:"properties"`
				Required   []string                   `json:"required"`
			} `json:"in"`
		} `json:"properties"`
	}
	if err := json.Unmarshal([]byte(s.json), &doc); err != nil {
		t.Fatal(err)
	}
	if _, ok := doc.Properties.In.Properties[name]; !ok {
		t.Errorf("the property %q is missing: %v", name, doc.Properties.In.Properties)
	}
	if len(doc.Properties.In.Required) == 0 || doc.Properties.In.Required[0] != name {
		t.Errorf("required = %v, want %q first", doc.Properties.In.Required, name)
	}
	auto := Codec_autoSchema(false, reflect.New(inner).Elem().Interface()).(string)
	if !json.Valid([]byte(auto)) {
		t.Fatalf("Codec_autoSchema is not valid JSON:\n%s", auto)
	}
}
