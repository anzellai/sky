//go:build !js

package rt

// stdlib_http_server.go — the net/http outbound-client kernels split out of
// stdlib_extra.go so the Sky.Spa CLIENT target (GOOS=js GOARCH=wasm, TinyGo)
// does not import net/http, which TinyGo cannot compile. The client issues its
// HTTP through the browser `fetch` API instead (Http_get / Http_post in
// http_wasm.go). The SERVER build (//go:build !js) compiles these here exactly
// as before — moving a function between files in the same package changes
// nothing the server emits. The portable helpers these used (HttpResponse,
// Http_parseQuery via net/url, isRecordArg, recordField, httpEnvTimeout) stay
// in stdlib_extra.go / rt.go so the client keeps them.

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"time"
)

// skyHTTPClient — the shared outbound client, built ONCE on first use (see the
// note that was in stdlib_extra.go: first use is necessarily after every
// init(), so a .env SKY_HTTP_CLIENT_TIMEOUT has been applied by then).
var skyHTTPClientOnce = sync.OnceValue(newSkyHttpClient)

// httpResponseHeaders is the `headers` Dict of an HTTP client response: the
// first value of each header, under its canonical name (canonicalHeaderDict).
func httpResponseHeaders(h http.Header) SkyDict[string] {
	return canonicalHeaderDict(firstHeaderValues(h))
}

func skyHTTPClient() *http.Client { StackGuard(); return skyHTTPClientOnce() }

// skyHTTPClientTimeout — the whole-request deadline for outbound HTTP,
// resolved from the environment at the moment it is asked for.
func skyHTTPClientTimeout() time.Duration {
	// 30s default. SKY_HTTP_CLIENT_TIMEOUT may only shorten it (v0.33.0;
	// "0" no longer turns it off). A request to a slow upstream (an LLM API)
	// sets a longer one in code with Http.withTimeout.
	return httpEnvTimeout("SKY_HTTP_CLIENT_TIMEOUT", 30*time.Second)
}

func newSkyHttpClient() *http.Client {
	StackGuard()
	// Every connection comes from skyDialer and every redirect goes through
	// skyCheckRedirect (http_egress.go): metadata addresses refused, the
	// request's Http.publicOnly / allowPrivate / allowMetadata applied at dial
	// time, secret headers dropped on a cross-origin redirect.
	return newSkyClient(skyClientOptions{
		Timeout: skyHTTPClientTimeout(),
		// Mock-by-default in test mode: intercept every outbound request (fixture
		// or fail-closed). A transparent passthrough outside test mode. See
		// test_http.go.
		Transport: &testHttpTransport{base: skyDefaultEgressTransport()},
	})
}

// Maximum response body size (64 MiB). Beyond this we truncate + error.
const clientMaxBodyBytes = 64 << 20

func readBoundedBody(body io.ReadCloser) (string, error) {
	defer body.Close()
	limited := io.LimitReader(body, clientMaxBodyBytes+1)
	buf, err := io.ReadAll(limited)
	if err != nil {
		return "", err
	}
	if int64(len(buf)) > clientMaxBodyBytes {
		return "", fmt.Errorf("response body exceeds %d bytes", clientMaxBodyBytes)
	}
	return string(buf), nil
}

// P8/Http typed companion — Task-shaped string in, HttpResponse out.
func Http_getT(url string) func() SkyResult[string, HttpResponse] {
	return func() SkyResult[string, HttpResponse] {
		StackGuard()
		// Bounded by a Task.timeout deadline, as Http.get is.
		if left, ok := skyRemaining(); ok && left <= 0 {
			return Err[string, HttpResponse]("http.get: the deadline passed before the request was sent")
		}
		// Strict mode (App.withOriginsOnly): a plain URL is refused. The text
		// names the origin only, never the path or the query.
		if err := egressStrictRefusalOf(egressPolicy{}, url); err != nil {
			msg := "outbound request refused by strict mode (App.withOriginsOnly)"
			var ref *EgressRefusedError
			if errors.As(err, &ref) {
				msg = ref.Error()
			}
			return Err[string, HttpResponse]("http.get: " + msg)
		}
		ctx, cancel := httpOutboundContext()
		defer cancel()
		req, err := http.NewRequestWithContext(ctx, "GET", url, nil)
		if err != nil {
			return Err[string, HttpResponse]("http.get: " + redactURLError(err, url))
		}
		resp, err := skyHTTPClient().Do(req)
		if err != nil {
			var ref *EgressRefusedError
			if errors.As(err, &ref) {
				return Err[string, HttpResponse]("http.get: " + ref.Error())
			}
			return Err[string, HttpResponse]("http.get: " + redactURLError(err, url))
		}
		body, err := readBoundedBody(resp.Body)
		if err != nil {
			return Err[string, HttpResponse]("http.get read: " + redactURLError(err, url))
		}
		return Ok[string, HttpResponse](HttpResponse{
			Status:  resp.StatusCode,
			Body:    body,
			Headers: httpResponseHeaders(resp.Header),
		})
	}
}

// Http.request supports two calling shapes:
//
//   - Positional (legacy): `Http.request method url body headers` →
//     `Http_request(method, url, body, headers)`
//   - Record (Elm-style): `Http.request { method, url, headers, body }`
//     — single Sky record argument. This is the documented form in
//     templates/CLAUDE.md and matches Elm's `Http.request` API.
func Http_request(firstArg any, rest ...any) any {
	return httpRequestWith(false, false, firstArg, rest...)
}

// Egress_requestMetadata is Http.request for the stdlib's own calls to a cloud
// metadata server (Std.Ai.Cloud.Google, Std.Ai.Store). It is the ONLY path
// that may reach a metadata or link-local address (http_egress.go). It has no
// Sky name a program can call: the stdlib binds it with `Ffi.kernel`, and
// `Sky.Ffi` is stdlib-only ([E1011]). There is no `Http.allowMetadata` and no
// request field that opens these addresses (v0.33.0).
func Egress_requestMetadata(req any) any {
	spaForgeKernel("Egress_requestMetadata")
	return httpRequestWith(true, true, req)
}

// Egress_requestStdlib is Http.request for the stdlib's own calls
// (Std.Ai.Provider, Std.Ai.Store, Std.Ai.Cloud.Google, Std.App), v0.35.8
// (#552). Strict mode (App.withOriginsOnly, SKY_HTTP_EGRESS=origins) does not
// refuse it; every other rule applies as for Http.request (metadata refused,
// Http.publicOnly / allowPrivate, App.withPublicEgress). Like
// Egress_requestMetadata it has no Sky name a program can call: the stdlib
// binds it with `Ffi.kernel`, and `Sky.Ffi` is stdlib-only ([E1011]).
func Egress_requestStdlib(req any) any {
	spaForgeKernel("Egress_requestStdlib")
	return httpRequestWith(false, true, req)
}

// httpRequestWith is Http.request; allowMetadata is set only by
// Egress_requestMetadata and stdlib only by the two stdlib kernels, never
// from the request record.
func httpRequestWith(allowMetadata, stdlib bool, firstArg any, rest ...any) any {
	var method, url, body string
	var headers any
	// v0.15.44: per-request timeout / redirect overrides.
	timeoutMs := -1 // -1 = inherit skyHttpClient default
	followRedirects := true
	maxRedirects := 10
	minRemainingMs := 0     // Http.withMinRemaining; 0 = refuse only past the deadline
	var egress egressPolicy // Http.publicOnly / allowPrivate (http_egress.go)
	if isRecordArg(firstArg) {
		egress = httpEgressFromRecord(firstArg)
		method = fmt.Sprintf("%v", stackShallow(recordField(firstArg, "Method", "method")))
		url = fmt.Sprintf("%v", stackShallow(recordField(firstArg, "Url", "url")))
		body = fmt.Sprintf("%v", stackShallow(recordField(firstArg, "Body", "body")))
		headers = recordField(firstArg, "Headers", "headers")
		if t := recordField(firstArg, "Timeout", "timeout"); t != nil {
			timeoutMs = AsInt(t)
		}
		if fr := recordField(firstArg, "FollowRedirects", "followRedirects"); fr != nil {
			if b, ok := fr.(bool); ok {
				followRedirects = b
			}
		}
		if mr := recordField(firstArg, "MaxRedirects", "maxRedirects"); mr != nil {
			maxRedirects = AsInt(mr)
			if maxRedirects <= 0 {
				maxRedirects = 10
			}
		}
		if m := recordField(firstArg, "MinRemaining", "minRemaining"); m != nil {
			minRemainingMs = AsInt(m)
		}
	} else {
		method = fmt.Sprintf("%v", stackShallow(firstArg))
		if len(rest) >= 1 {
			url = fmt.Sprintf("%v", stackShallow(rest[0]))
		}
		if len(rest) >= 2 {
			body = fmt.Sprintf("%v", stackShallow(rest[1]))
		}
		if len(rest) >= 3 {
			headers = rest[2]
		}
	}
	if method == "" {
		method = "GET"
	}
	egress.allowMetadata = allowMetadata
	egress.stdlib = stdlib
	return func() any {
		// A Task.timeout deadline refuses the call before it is sent when
		// the deadline has passed, or when less than `minRemaining` ms is
		// left (Http.withMinRemaining).
		if r := httpDeadlineRefusal("Http.request", minRemainingMs); r != nil {
			return r
		}
		// One client span per call, as Http.get and Http.post have. The
		// span records the redacted URL (WithHTTPClientSpan). No trace
		// headers are added: Http.request sends exactly the headers the
		// app gave it.
		return WithHTTPClientSpan(method, url, func() any {
			return httpRequestDo(method, url, body, headers, timeoutMs, followRedirects, maxRedirects, egress)
		})
	}
}

// httpRequestDo runs one Http.request call (see Http_request).
//
// The request carries the calling goroutine's trace context
// (httpOutboundContext): the client span is its parent for any
// instrumentation that reads the request context, and a Task.timeout deadline
// stops the call. Before v0.30.0 it was sent with context.Background(), so a
// deadline-bound Http.request ran on until the client timeout.
func httpRequestDo(method, url, body string, headers any, timeoutMs int, followRedirects bool, maxRedirects int, egress egressPolicy) any {
	StackGuard()
	ctx, cancel := httpOutboundContext()
	defer cancel()
	ctx = withEgressPolicy(ctx, egress)
	// An Http.atOrigin request: refused before it is sent (and before a test-mode
	// mock answers) when its URL does not have its origin.
	if err := egressOriginRefusalOf(egress, url); err != nil {
		return egressRefusalErr("Http.request", err)
	}
	// Strict mode (App.withOriginsOnly): a request not built with
	// Http.atOrigin is refused before it is sent (and before a test-mode mock
	// answers).
	if err := egressStrictRefusalOf(egress, url); err != nil {
		return egressRefusalErr("Http.request", err)
	}
	req, err := http.NewRequestWithContext(ctx, method, url, strings.NewReader(body))
	if err != nil {
		return Err[any, any](ErrNetwork("http.request: " + redactURLError(err, url)))
	}
	applyHttpHeaders(req, headers)
	if err := egressOriginHeaderRefusal(egress, req.URL, req.Header); err != nil {
		return egressRefusalErr("Http.request", err)
	}
	client := skyHTTPClient()
	if timeoutMs >= 0 || !followRedirects || maxRedirects != 10 {
		client = httpClientFor(timeoutMs, followRedirects, maxRedirects)
	}
	resp, err := client.Do(req)
	if err != nil {
		if r := httpDeadlinePassed("Http.request"); r != nil {
			return r
		}
		if r := egressRefusalErr("Http.request", err); r != nil {
			return r
		}
		return Err[any, any](ErrNetwork("http.request do: " + redactURLError(err, url)))
	}
	rb, err := readBoundedBody(resp.Body)
	if err != nil {
		if r := httpDeadlinePassed("Http.request"); r != nil {
			return r
		}
		return Err[any, any](ErrNetwork("http.request read: " + redactURLError(err, url)))
	}
	return Ok[any, any](HttpResponse{
		Status:  resp.StatusCode,
		Body:    rb,
		Headers: httpResponseHeaders(resp.Header),
	})
}

// httpOutboundContext is the context an Http.request call is sent with: the
// calling goroutine's trace context (span parentage, request id) without its
// cancellation, bounded by the Task.timeout deadline when one is in force.
// The end of the HTTP request that started the work does not cancel the call
// (Http.request never did), but the deadline does.
func httpOutboundContext() (context.Context, context.CancelFunc) {
	ctx := context.WithoutCancel(CurrentTraceContext())
	if dl, ok := currentSkyDeadline(); ok {
		// A latest-wins RPC (App.withLatestRpc) stops when a newer call
		// supersedes it.
		return spaWithSupersede(context.WithDeadline(ctx, dl))
	}
	return spaWithSupersede(ctx, func() {})
}

// The http domain's failure code for a call refused by Http.withMinRemaining.
const httpCodeDeadlineTooShort = "DeadlineTooShort"

// httpDeadlineRefusal refuses an outbound call before it is sent: with the
// deadline's DeadlineExceeded error once the Task.timeout deadline has passed,
// and with a DeadlineTooShort error (kind Timeout, domain "http", not
// retryable) when less than minMs milliseconds are left. nil means send it.
func httpDeadlineRefusal(op string, minMs int) any {
	if r := spaSupersededRefusal(op); r != nil {
		return r
	}
	left, ok := skyRemaining()
	if !ok {
		return nil
	}
	if left <= 0 {
		return Err[any, any](deadlineExceededError(op, -1))
	}
	if minMs > 0 && left < time.Duration(minMs)*time.Millisecond {
		leftMs := int(left / time.Millisecond)
		f := DomainFailure{
			Domain:       "http",
			Code:         httpCodeDeadlineTooShort,
			RetryAfterMs: -1,
		}.With("op", op).
			With("minRemainingMs", strconv.Itoa(minMs)).
			With("remainingMs", strconv.Itoa(leftMs))
		msg := fmt.Sprintf("%s: refused before sending, %d ms left before the deadline and the request needs %d ms", op, leftMs, minMs)
		return Err[any, any](ErrDomain(errKindTimeout, msg, f))
	}
	return nil
}

// httpDeadlinePassed turns a transport failure into the deadline's
// DeadlineExceeded error when the Task.timeout deadline has passed (the
// request context stopped the call), and returns nil otherwise.
func httpDeadlinePassed(op string) any {
	if dl, ok := currentSkyDeadline(); ok && !time.Now().Before(dl) {
		return Err[any, any](deadlineExceededError(op, -1))
	}
	return nil
}

// httpClientFor returns a *http.Client that honours per-request
// overrides on top of the shared skyHttpClient transport. timeoutMs<0
// inherits the default; ==0 is no timeout; >0 is the code's timeout
// (Http.withTimeout). SKY_HTTP_CLIENT_TIMEOUT may only shorten the code's
// value (v0.33.0, httpEnvTimeout). followRedirects=false returns the first
// response (resp.Body must still be read & closed).
func httpClientFor(timeoutMs int, followRedirects bool, maxRedirects int) *http.Client {
	timeout := skyHTTPClient().Timeout
	if timeoutMs == 0 {
		timeout = httpEnvTimeout("SKY_HTTP_CLIENT_TIMEOUT", 0)
	} else if timeoutMs > 0 {
		timeout = httpEnvTimeout("SKY_HTTP_CLIENT_TIMEOUT", time.Duration(timeoutMs)*time.Millisecond)
	}
	return newSkyClient(skyClientOptions{
		Transport:    skyHTTPClient().Transport,
		Timeout:      timeout,
		NoRedirects:  !followRedirects,
		MaxRedirects: maxRedirects,
	})
}

// applyHttpHeaders: Sky-side headers can arrive as `[(k, v), ...]`
// (list of tuples — the Elm convention, what users write in the
// record literal), `map[string]any` (legacy), or nil.
func applyHttpHeaders(req *http.Request, headers any) {
	if headers == nil {
		return
	}
	if d, ok := headers.(skyDictAny); ok {
		headers = dictToMapAny(d)
	}
	if hm, ok := headers.(map[string]any); ok {
		for k, v := range hm {
			req.Header.Set(k, fmt.Sprintf("%v", stackShallow(v)))
		}
		return
	}
	rv := reflect.ValueOf(headers)
	if rv.Kind() == reflect.Slice {
		for i := 0; i < rv.Len(); i++ {
			item := rv.Index(i).Interface()
			iv := reflect.ValueOf(item)
			if iv.Kind() != reflect.Struct {
				continue
			}
			v0 := iv.FieldByName("V0")
			v1 := iv.FieldByName("V1")
			if v0.IsValid() && v1.IsValid() {
				req.Header.Set(
					fmt.Sprintf("%v", stackShallow(v0.Interface())),
					fmt.Sprintf("%v", stackShallow(v1.Interface())),
				)
			}
		}
	}
}
