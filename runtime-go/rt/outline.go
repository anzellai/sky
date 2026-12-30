package rt

// Outline runs f and returns its result. The compiler emits it around a large
// branch of a large function (`return rt.Outline(func() T { … })`, the
// outlining pass in rust/crates/lower/src/shape.rs), so the branch is its own
// Go function with its own stack frame and stack maps. Without it, one `update`
// with thousands of `case` arms was one Go function whose stack-map table grew
// with the square of its size: 297 MB of read-only data, which a WebAssembly
// module keeps in linear memory (issue #547).
//
// It must stay out of line: inlining it would let the Go inliner copy f's body
// back into the caller. f does not escape, so the closure and the locals it
// captures stay on the caller's stack.
//
//go:noinline
func Outline[T any](f func() T) T {
	return f()
}

// Step is how a chunk of `case` arms, outlined into its own function, tells
// its caller what happened (rt.OutlineStep, the chunking in
// rust/crates/lower/src/shape.rs): K is 0 when no arm matched (the next chunk
// runs), 1 when an arm returned V, and 2 when an arm made a TCO jump (the
// caller's loop continues; the arm has already assigned its parameters).
type Step[T any] struct {
	V T
	K int
}

// StepNext is a chunk in which no arm matched.
func StepNext[T any]() Step[T] { return Step[T]{} }

// StepReturn is a chunk whose arm returned v.
func StepReturn[T any](v T) Step[T] { return Step[T]{V: v, K: 1} }

// StepJump is a chunk whose arm made a TCO jump.
func StepJump[T any]() Step[T] { return Step[T]{K: 2} }

// OutlineStep runs a chunk of arms (see Step). Out of line, like Outline.
//
//go:noinline
func OutlineStep[T any](f func() Step[T]) Step[T] {
	return f()
}
