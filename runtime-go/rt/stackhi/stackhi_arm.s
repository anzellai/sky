#include "textflag.h"

// func Hi() uintptr
//
// arm keeps g in R10 (named g). g.stack.hi is at offset 4.
TEXT ·Hi(SB),NOSPLIT,$0-4
	MOVW 4(g), R0
	MOVW R0, ret+0(FP)
	RET
