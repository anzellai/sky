//go:build !js

package rt

// The erased-argument twins (kernel_twins.go, #230) of the Std.Db kernels,
// which exist only off the wasm client (db_codec.go, db_store_problem.go are
// `!js`). A Sky.Spa client never calls them: Std.Db runs on the server.
func Db_dialectT(conn any) string            { return Db_dialect(conn).(string) }
func Db_storeProblemT(table, msg any) string { return Db_storeProblem(table, msg).(string) }
