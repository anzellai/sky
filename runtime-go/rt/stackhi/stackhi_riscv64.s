#include "textflag.h"

// func Hi() uintptr
//
// riscv64 keeps g in X27 (named g). g.stack.hi is at offset 8.
TEXT ·Hi(SB),NOSPLIT,$0-8
	MOV 8(g), X10
	MOV X10, ret+0(FP)
	RET
