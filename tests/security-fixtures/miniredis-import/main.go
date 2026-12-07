// Falsifier fixture for scripts/ci/go-test-module-ban.sh: a NON-test file
// that imports miniredis. The ban MUST fail on it. The module files are
// stored as go.mod.fixture; miniredis is replaced by the local stub so the
// check runs offline.
package main

import "github.com/alicebob/miniredis/v2"

func main() { miniredis.Touch() }
