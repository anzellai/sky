//go:build mips64 || mips64le

#include "textflag.h"

// func Hi() uintptr
//
// mips64 keeps g in R30 (named g). g.stack.hi is at offset 8.
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVV 8(g), R1
	MOVV R1, ret+0(FP)
	RET
