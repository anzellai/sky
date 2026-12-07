//go:build js

package rt

// stackMachineRAM: a browser does not tell its memory; the budget is the cap.
func stackMachineRAM() uint64 { return 0 }
