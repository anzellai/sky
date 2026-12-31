//go:build !js

package console_app

// The embedded console under strict mode (App.withOriginsOnly, #552): its reads
// of the host are built with Http.atOrigin from SKY_PARENT_URL, so the host's
// strict mode does not refuse them.

import (
	"testing"

	rt "sky-app/rt"
)

func TestConsoleStore_ReadsHostUnderOriginsOnly(t *testing.T) {
	consoleHost(t)
	pairs := []any{rt.T2[any, any]{V0: "originsOnly", V1: "on"}}
	if r, _ := rt.Std_App_installSecurity(pairs).(func() any)().(rt.SkyResult[any, any]); r.Tag != 0 {
		t.Fatalf("install originsOnly: %v", r.ErrValue)
	}
	t.Cleanup(func() {
		_ = rt.Std_App_installSecurity([]any{}).(func() any)()
	})
	if !rt.AppSecurityConfig().OriginsOnly {
		t.Fatal("strict mode is not on")
	}
	model := Main_init_(nil).V0
	ov := rt.Task_run(model.Store.ReadOverview(struct{}{}))
	if ov.Tag != 0 {
		t.Fatalf("the console's overview read was refused under strict mode: %+v", ov.ErrValue)
	}
	// A plain request from the same process is refused.
	if r, _ := rt.AnyTaskRun(rt.Http_get(model.ParentUrl + "/_sky/healthz")).(rt.SkyResult[any, any]); r.Tag == 0 {
		t.Fatal("a plain request passed strict mode")
	}
}
