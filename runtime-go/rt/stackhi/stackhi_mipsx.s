//go:build mips || mipsle

#include "textflag.h"

// func Hi() uintptr
//
// mips keeps g in R30 (named g). g.stack.hi is at offset 4.
TEXT ·Hi(SB),NOSPLIT,$0-4
	MOVW 4(g), R1
	MOVW R1, ret+0(FP)
	RET
