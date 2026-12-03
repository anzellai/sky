// Falsifier fixture for gate-codeql: an HTTP handler that runs a command
// named by request input (CWE-078). CodeQL's go/command-injection query MUST
// report it. No normal CodeQL run builds this directory (the Go analysis
// builds runtime-go and tools/ only); the falsifier builds it on its own.
package main

import (
	"net/http"
	"os/exec"
)

func handler(w http.ResponseWriter, r *http.Request) {
	out, _ := exec.Command(r.URL.Query().Get("cmd")).Output()
	_, _ = w.Write(out)
}

func main() {
	http.HandleFunc("/run", handler)
	_ = http.ListenAndServe("127.0.0.1:8080", nil)
}
