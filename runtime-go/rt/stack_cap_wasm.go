//go:build wasm

package rt

// stackCapBytes is the Go stack cap set at start on wasm: 128 MiB, the same
// figure as the 32-bit fallback. A wasm client (a browser tab, often on a
// phone) has a 32-bit address space and no GOMEMLIMIT, so a 512 MiB cap let a
// runaway recursion grow linear memory to about 768 MiB before the refusal,
// which can kill the tab first. With 128 MiB the budget is 112 MiB (7/8), the
// refusal stays the classified RecursionLimit, and memory stays near 200 MiB.
const stackCapBytes = 1 << 27
