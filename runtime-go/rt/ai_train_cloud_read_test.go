package rt

import (
	"os"
	"path/filepath"
	"testing"
)

// gosec review (v0.33.0): aiTrainReadCloud ignored the json.Unmarshal error,
// and Unmarshal fills the fields it read before the bad one. A damaged
// cloud.json then looked like a live Vertex job (backend and job set, the
// rest zero). A file that does not decode is now no cloud record at all.
func TestAiTrainReadCloudRefusesAPartialRecord(t *testing.T) {
	dir := t.TempDir()
	bad := `{"backend":"vertex","job":"projects/p/jobs/1","attempt":"not a number"}`
	if err := os.WriteFile(filepath.Join(dir, aiTrainCloudFile), []byte(bad), 0o600); err != nil {
		t.Fatal(err)
	}
	if c := aiTrainReadCloud(dir); c != (aiTrainCloud{}) {
		t.Fatalf("a damaged cloud.json gave a partial record: %+v", c)
	}
	good := `{"backend":"vertex","job":"projects/p/jobs/1","attempt":2}`
	if err := os.WriteFile(filepath.Join(dir, aiTrainCloudFile), []byte(good), 0o600); err != nil {
		t.Fatal(err)
	}
	if c := aiTrainReadCloud(dir); c.Backend != "vertex" || c.Attempt != 2 {
		t.Fatalf("a good cloud.json was not read: %+v", c)
	}
}
