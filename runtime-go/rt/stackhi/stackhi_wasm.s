#include "textflag.h"

// func Hi() uintptr
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVD g, R1
	MOVD 8(R1), R2
	MOVD R2, ret+0(FP)
	RET
