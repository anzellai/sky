// Falsifier fixture for scripts/ci/supply-chain-falsify.sh: a Go module that
// calls golang-jwt/jwt v5.2.1, which has a known vulnerability
// (GO-2025-3553, fixed in v5.2.2). govulncheck MUST report it. The module
// file is stored as go.mod.fixture so no dependency scanner or Dependabot
// reads it as part of the repository.
package main

import (
	"fmt"
	"os"

	"github.com/golang-jwt/jwt/v5"
)

func main() {
	tok, err := jwt.Parse(os.Args[1], func(*jwt.Token) (any, error) { return []byte("k"), nil })
	fmt.Println(tok, err)
}
