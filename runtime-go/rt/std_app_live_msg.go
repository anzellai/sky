package rt

import "reflect"

// The Msg type of a Sky.Live app, known at config time.
//
// A direct-send (`window.__sky_send("Name", args)`) names a constructor with a
// client-supplied string. The runtime resolves it only within the app's own Msg
// ADT (live_direct_send.go). It used to read that ADT from update's Go
// signature. Under Std.App and Live.config the update the runtime holds is an
// `any`-typed adapter of the user's typed update, so the signature names no
// type, and the ADT was known only after a Msg had reached update or one was in
// the session's handler map. A page whose only control is a script got
// `400 unknown Msg constructor` on its first direct-send.
//
// The compiler knows the Msg type statically: it is the `msg` parameter of the
// `App` / `AppConfig` value. At a call of `App.app` / `App.web` /
// `Live.config` whose `msg` is a concrete sealed ADT, the lowering emits
// `rt.LiveMsgTypeOf[Main_Msg]()` and hands it to the config
// (`rt.AppWithLiveMsgType` for an `App`, `Std_App_liveWithMsgType` for an
// `AppConfig`; rust/crates/lower/src/lower.rs, `live_msg_type_of_tea`). Std.App
// carries it in the App's `liveMsgType` field into its `Live.config` chain. The
// runtime reads it at boot under the cfg key "MsgType" (live_serve.go).

// liveMsgType is the compiler-made witness of an app's Msg ADT. The type is
// unexported, so no Sky value or client input can make one: only
// LiveMsgTypeOf does.
type liveMsgType struct{ adt string }

// LiveMsgTypeOf is the witness for the Msg ADT M: its package-qualified Go type
// name (`main.Main_Msg`, `console_app.State_Msg`), the key the ADT registry and
// expectedMsgAdt use. It is nil when M names no Go type of its own (an `any`, or
// the `rt.SkyADT` alias of a non-sealed ADT), so the runtime keeps its other
// sources.
func LiveMsgTypeOf[M any]() any {
	t := reflect.TypeOf((*M)(nil)).Elem()
	if t == reflect.TypeOf(SkyADT{}) || t.Name() == "" || t.PkgPath() == "" {
		return nil
	}
	return liveMsgType{adt: t.String()}
}

// liveMsgTypeAdt is the ADT a witness names, or "" for anything that is not a
// witness of a registered ADT. A name with no registered constructor would
// resolve nothing, so it is dropped rather than trusted.
func liveMsgTypeAdt(v any) string {
	w, ok := v.(liveMsgType)
	if !ok || w.adt == "" {
		return ""
	}
	adtVariantRegistryMu.RLock()
	_, known := adtVariantCtors[w.adt]
	adtVariantRegistryMu.RUnlock()
	if !known {
		return ""
	}
	return w.adt
}

// Std_App_noLiveMsgType is the `liveMsgType` of an App the lowering has not
// tagged: no witness.
func Std_App_noLiveMsgType(_ any) any { return nil }

// Std_App_liveWithMsgType stores the App's witness in its Live config under
// "MsgType". A nil witness leaves the config as it is.
func Std_App_liveWithMsgType(witness, cfg any) any {
	if _, ok := witness.(liveMsgType); !ok {
		return cfg
	}
	src, ok := cfg.(map[string]any)
	if !ok {
		return cfg
	}
	out := make(map[string]any, len(src)+1)
	for k, v := range src {
		out[k] = v
	}
	out["MsgType"] = witness
	return out
}

// AppWithLiveMsgType sets the `liveMsgType` field of a Std.App `App` value to
// witness. An App is the stdlib ADT `App { … }`: an rt.SkyADT whose one field
// is the record of `any` fields. Any other shape is returned unchanged (the
// runtime then keeps its fallback), and so is a nil witness.
func AppWithLiveMsgType[T any](app T, witness any) T {
	if _, ok := witness.(liveMsgType); !ok {
		return app
	}
	adt, ok := any(app).(SkyADT)
	if !ok || len(adt.Fields) != 1 {
		return app
	}
	rv := reflect.ValueOf(adt.Fields[0])
	if !rv.IsValid() || rv.Kind() != reflect.Struct {
		return app
	}
	cp := reflect.New(rv.Type()).Elem()
	cp.Set(rv)
	f := cp.FieldByName("LiveMsgType")
	if !f.IsValid() || !f.CanSet() || f.Kind() != reflect.Interface {
		return app
	}
	f.Set(reflect.ValueOf(witness))
	adt.Fields = []any{cp.Interface()}
	out, ok := any(adt).(T)
	if !ok {
		return app
	}
	return out
}
