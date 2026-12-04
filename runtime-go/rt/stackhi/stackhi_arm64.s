#include "textflag.h"

// func Hi() uintptr
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVD 8(g), R0
	MOVD R0, ret+0(FP)
	RET
