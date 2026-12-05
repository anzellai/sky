//go:build ppc64 || ppc64le

#include "textflag.h"

// func Hi() uintptr
//
// ppc64 keeps g in R30 (named g). g.stack.hi is at offset 8.
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVD 8(g), R3
	MOVD R3, ret+0(FP)
	RET
