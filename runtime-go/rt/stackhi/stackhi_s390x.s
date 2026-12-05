#include "textflag.h"

// func Hi() uintptr
//
// s390x keeps g in R13 (named g). g.stack.hi is at offset 8.
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVD 8(g), R3
	MOVD R3, ret+0(FP)
	RET
