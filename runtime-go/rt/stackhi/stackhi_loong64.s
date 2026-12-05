#include "textflag.h"

// func Hi() uintptr
//
// loong64 keeps g in R22 (named g). g.stack.hi is at offset 8.
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVV 8(g), R4
	MOVV R4, ret+0(FP)
	RET
