//go:build !js

package rt

import (
	"fmt"
	"net/http"
	"strings"
)

// http_notjs.go — the host (server / CLI / desktop) implementation of the
// untyped Http.get / Http.post kernels. These use Go's net/http client and
// block the calling goroutine until the response arrives — correct for the
// server backends, where Cmd.perform runs each Task in its own goroutine
// (see live.go runPerform).
//
// The client (GOOS=js GOARCH=wasm) counterpart lives in http_wasm.go
// (//go:build js): there is no goroutine scheduler to hide a blocking round
// trip behind, so the wasm build calls the browser `fetch` API and returns a
// jsAsync the single-threaded Sky.Spa interpreter resolves via Promise
// .then/.catch. Both builds return the SAME Sky shape —
// `Task Error HttpResponse` (an `Ok[any,any](HttpResponse)` / `Err[any,any]`
// thunk) — so `Sky.Core.Http.get`/`post` are identical Sky surfaces on either
// target. Split out of stdlib_extra.go so the two builds can diverge on the
// transport without diverging on the contract.

// Http.get : String -> Task Error HttpResponse
func Http_get(url any) any {
	u := fmt.Sprintf("%v", stackShallow(url))
	return func() any {
		if r := httpDeadlineRefusal("Http.get", 0); r != nil {
			return r
		}
		// Strict mode (App.withOriginsOnly): a plain URL is refused.
		if err := egressStrictRefusalOf(egressPolicy{}, u); err != nil {
			return egressRefusalErr("Http.get", err)
		}
		return WithHTTPClientSpan("GET", u, func() any {
			StackGuard()

			req, err := http.NewRequest("GET", u, nil)
			if err != nil {
				return Err[any, any](ErrNetwork("http.get: " + redactURLError(err, u)))
			}
			// Carry the current trace context + inject W3C traceparent
			// so the downstream service nests under this client span.
			// A latest-wins RPC (App.withLatestRpc) stops when superseded.
			sctx, scancel := spaWithSupersede(CurrentTraceContext(), func() {})
			defer scancel()
			req = req.WithContext(sctx)
			InjectTraceHeaders(req)
			resp, err := skyHTTPClient().Do(req)
			if err != nil {
				if r := httpDeadlinePassed("Http.get"); r != nil {
					return r
				}
				if r := egressRefusalErr("Http.get", err); r != nil {
					return r
				}
				return Err[any, any](ErrNetwork("http.get: " + redactURLError(err, u)))
			}
			body, err := readBoundedBody(resp.Body)
			if err != nil {
				if r := httpDeadlinePassed("Http.get"); r != nil {
					return r
				}
				return Err[any, any](ErrNetwork("http.get read: " + redactURLError(err, u)))
			}
			return Ok[any, any](HttpResponse{
				Status:  resp.StatusCode,
				Body:    body,
				Headers: httpResponseHeaders(resp.Header),
			})
		})
	}
}

// Http.post : String -> String -> Task Error HttpResponse
// (url, body)
func Http_post(url any, body any) any {
	u := fmt.Sprintf("%v", stackShallow(url))
	b := fmt.Sprintf("%v", stackShallow(body))
	return func() any {
		if r := ssrSuppressedWrite("http.post"); r != nil {
			return r
		}
		if r := httpDeadlineRefusal("Http.post", 0); r != nil {
			return r
		}
		if err := egressStrictRefusalOf(egressPolicy{}, u); err != nil {
			return egressRefusalErr("Http.post", err)
		}
		return WithHTTPClientSpan("POST", u, func() any {
			StackGuard()

			req, err := http.NewRequest("POST", u, strings.NewReader(b))
			if err != nil {
				return Err[any, any](ErrNetwork("http.post: " + redactURLError(err, u)))
			}
			req.Header.Set("Content-Type", "application/json")
			// A latest-wins RPC (App.withLatestRpc) stops when superseded.
			sctx, scancel := spaWithSupersede(CurrentTraceContext(), func() {})
			defer scancel()
			req = req.WithContext(sctx)
			InjectTraceHeaders(req)
			resp, err := skyHTTPClient().Do(req)
			if err != nil {
				if r := httpDeadlinePassed("Http.post"); r != nil {
					return r
				}
				if r := egressRefusalErr("Http.post", err); r != nil {
					return r
				}
				return Err[any, any](ErrNetwork("http.post: " + redactURLError(err, u)))
			}
			rb, err := readBoundedBody(resp.Body)
			if err != nil {
				if r := httpDeadlinePassed("Http.post"); r != nil {
					return r
				}
				return Err[any, any](ErrNetwork("http.post read: " + redactURLError(err, u)))
			}
			return Ok[any, any](HttpResponse{
				Status:  resp.StatusCode,
				Body:    rb,
				Headers: httpResponseHeaders(resp.Header),
			})
		})
	}
}
