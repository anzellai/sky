#include "textflag.h"

// func Hi() uintptr
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOVQ (TLS), AX
	MOVQ 8(AX), AX
	MOVQ AX, ret+0(FP)
	RET
