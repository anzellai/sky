#include "textflag.h"

// func Hi() uintptr
//
// 386 keeps g in thread-local storage. g.stack.hi is at offset 4 (two
// 32-bit words: lo, hi).
TEXT ·Hi(SB),NOSPLIT,$0-4
	MOVL (TLS), AX
	MOVL 4(AX), AX
	MOVL AX, ret+0(FP)
	RET
