//go:build !js

package rt

// stackMachineRAM is the machine's memory in bytes, 0 when unknown.
func stackMachineRAM() uint64 { return detectRAMBytes() }
