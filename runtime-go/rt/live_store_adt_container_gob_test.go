// live_store_adt_container_gob_test.go — a stdlib ADT whose payload is a
// typed container (an UNNAMED slice or map) must survive a DB-backed session
// store, in the writing process AND in a freshly started one.
//
// The defect (v0.33.1): a Sky.Live model with a `Std.I18n.Text` field
// (`Text__Message String (List ( String, String, String ))`) could not be
// stored by the sqlite / postgres / redis store:
//
//	gob: type not registered for interface: []rt.T3[string,string,string]
//
// A stdlib ADT is the `rt.SkyADT` carrier, so its payload sits in
// `Fields []any`: the typed list is behind an interface, and gob needs its
// concrete type registered. The encode walker registered only named structs,
// and the codegen boot list only named structs, so the unnamed slice was
// registered by neither. `Std.I18n.Overrides` and `Std.Money.Rates` have the
// same shape.
//
// The test runs each phase in its own process (the TestHelperProcess
// pattern of live_store_restart_test.go), because gob's name-to-type registry
// is per process: only a fresh process shows whether the BOOT registration
// alone lets a stored session decode.

package rt

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

// adtContainerModel stands for a generated Sky.Live model record whose
// fields are stdlib ADTs (`type Std_I18n_Text = rt.SkyADT`).
type adtContainerModel struct {
	Notice SkyADT // Std.I18n.Text
	Rates  SkyADT // Std.Money.Rates
	Extra  SkyADT // a bag ADT with a Dict-like map payload
}

const (
	adtContainerRoleEnv = "SKY_ADT_CONTAINER_GOB_ROLE"
	adtContainerFileEnv = "SKY_ADT_CONTAINER_GOB_FILE"
)

func adtContainerFixture() adtContainerModel {
	decimalOf := func(s string) SkyADT {
		return SkyADT{Tag: 0, SkyName: "Decimal__Internal", Fields: []any{s}}
	}
	return adtContainerModel{
		Notice: SkyADT{
			SkyOwner: "builtin:Std.I18n.Text", Tag: 0, SkyName: "Text__Message",
			Fields: []any{"shop.added", []T3[string, string, string]{
				{V0: "item", V1: "s", V2: "Tea"},
				{V0: "count", V1: "i", V2: "2"},
			}},
		},
		Rates: SkyADT{
			Tag: 0, SkyName: "Rates",
			Fields: []any{[]T3[string, string, SkyADT]{
				{V0: "GBP", V1: "EUR", V2: decimalOf("1.17")},
			}},
		},
		Extra: SkyADT{
			Tag: 0, SkyName: "Counts",
			Fields: []any{map[string]T2[string, int]{"a": {V0: "x", V1: 1}}},
		},
	}
}

// adtContainerBootList is what the compiler emits for a program that uses
// these ADTs: the model record, and a nil pointer to the Go type of each
// container field of a `rt.SkyADT` constructor
// (rust/crates/codegen/src/lib.rs, emit_program_raw).
func adtContainerBootList() []any {
	return []any{
		adtContainerModel{},
		(*[]T3[string, string, string])(nil),
		(*[]T3[string, string, SkyADT])(nil),
		(*map[string]T2[string, int])(nil),
	}
}

func TestAdtContainerGobHelperProcess(t *testing.T) {
	role := os.Getenv(adtContainerRoleEnv)
	if role == "" {
		return // an ordinary run, not a re-executed phase
	}
	path := os.Getenv(adtContainerFileEnv)
	switch role {
	case "writer":
		// The real store path: encodeSession registers by walking the value.
		s := &liveSession{model: adtContainerFixture()}
		s.setLastSeenTime(time.Now())
		blob, err := encodeSession(s)
		if err != nil {
			fmt.Printf("WRITER_ENCODE_ERR: %v\n", err)
			os.Exit(3)
		}
		if err := os.WriteFile(path, blob, 0o600); err != nil {
			fmt.Printf("WRITER_WRITE_ERR: %v\n", err)
			os.Exit(3)
		}
		fmt.Printf("WRITER_OK\n")
		os.Exit(0)
	case "reader-boot":
		// A fresh process with only the generated boot registration.
		RegisterSkyGobTypes(adtContainerBootList())
		adtContainerRead(path)
	case "reader-records-only":
		// The boot list as it was before the fix: named structs only.
		RegisterSkyGobTypes([]any{adtContainerModel{}})
		adtContainerRead(path)
	default:
		fmt.Printf("UNKNOWN_ROLE: %q\n", role)
		os.Exit(4)
	}
}

func adtContainerRead(path string) {
	blob, err := os.ReadFile(path)
	if err != nil {
		fmt.Printf("READ_FILE_ERR: %v\n", err)
		os.Exit(3)
	}
	sess, err := decodeSession(blob)
	if err != nil {
		fmt.Printf("DECODE_ERR: %v\n", err)
		os.Exit(1)
	}
	if !reflect.DeepEqual(sess.model, adtContainerFixture()) {
		fmt.Printf("VALUE_ERR: %#v\n", sess.model)
		os.Exit(1)
	}
	fmt.Printf("DECODE_OK\n")
	os.Exit(0)
}

func runAdtContainerRole(t *testing.T, role, path string) (string, error) {
	t.Helper()
	cmd := exec.Command(os.Args[0], "-test.run=^TestAdtContainerGobHelperProcess$", "-test.v")
	cmd.Env = append(os.Environ(), adtContainerRoleEnv+"="+role, adtContainerFileEnv+"="+path)
	out, err := cmd.CombinedOutput()
	return string(out), err
}

// A model holding stdlib ADTs with typed container payloads is stored, and a
// fresh process with the generated boot registration reads it back.
func TestSessionStoreStdlibAdtContainerSurvivesRestart(t *testing.T) {
	if testing.Short() {
		t.Skip("re-executes the test binary; skipped under -short")
	}
	path := filepath.Join(t.TempDir(), "session.gob")

	out, err := runAdtContainerRole(t, "writer", path)
	if err != nil || !strings.Contains(out, "WRITER_OK") {
		t.Fatalf("a model holding Std.I18n.Text / Std.Money.Rates could not be stored: %v\n%s",
			err, firstLine(out, "WRITER_"))
	}

	out, err = runAdtContainerRole(t, "reader-boot", path)
	if err != nil || !strings.Contains(out, "DECODE_OK") {
		t.Fatalf("a fresh process with the boot registration could not read the session: %v\n%s",
			err, firstLine(out, "_ERR"))
	}

	// The boot entries are load-bearing: without them a fresh process fails.
	out, err = runAdtContainerRole(t, "reader-records-only", path)
	if err == nil {
		t.Fatalf("a fresh process with no container registration decoded the session, " +
			"so this test does not reproduce the per-process gob registry")
	}
	if !strings.Contains(out, "DECODE_ERR") {
		t.Fatalf("reader-records-only failed, but not at decode:\n%s", out)
	}
}

// The encode walker registers the dynamic type at every interface boundary,
// whatever its kind: an unnamed slice, an unnamed map, a named int.
func TestGobRegisterAllRegistersContainersAtInterfaceBoundary(t *testing.T) {
	type adtBoundaryKind int
	type local struct{ V any }
	vals := []any{
		local{V: []T3[string, int, bool]{{V0: "a", V1: 1, V2: true}}},
		local{V: map[string]T2[bool, string]{"k": {V0: true, V1: "v"}}},
		local{V: [2]T2[int, int]{}},
		local{V: adtBoundaryKind(3)},
	}
	for _, v := range vals {
		gobRegisterAll(v)
		inner := reflect.TypeOf(v.(local).V)
		gobRegMu.Lock()
		ok := gobRegistered[inner]
		gobRegMu.Unlock()
		if !ok {
			t.Errorf("gobRegisterAll did not register %v found behind an interface", inner)
		}
	}
	// A basic kind gob already knows is not registered again.
	gobRegisterAll(local{V: "s"})
	gobRegMu.Lock()
	defer gobRegMu.Unlock()
	if gobRegistered[reflect.TypeOf("")] {
		t.Errorf("a basic kind must not be registered")
	}
}
