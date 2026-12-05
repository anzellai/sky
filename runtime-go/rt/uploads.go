//go:build !js

package rt

// uploads.go — multipart uploads (v0.32.6, P7).
//
// A multipart/form-data body is parsed only on a route that declared uploads
// (`Server.withMaxUpload`, or a Sky.Spa upload Msg, whose route the split
// marks with `App.withMaxUpload`'s value). Any other route reads it as a plain
// body of at most 1 MiB and parses no file.
//
// One parse. The CSRF middleware needs the `__sky_csrf` field of a form post
// that carries no header token. It used to call r.FormValue, which parsed the
// WHOLE body (32 MiB in memory, the rest in temporary files nobody deleted)
// before the route's limit applied, and consumed it: the handler then read an
// empty body. Now the middleware starts the one multipart parse (csrfFormToken
// below): it reads the fields that come before the first file, at most 64 KiB,
// until it finds `__sky_csrf` (a form Sky renders carries it as its first
// field), and hands the parse on in the request's context. The handler side
// (readMultipart) continues the same parse under the route's limit. A route
// that takes no upload, and every handler that is not a Sky route, gets the
// body back whole: the bytes the middleware read come first.
//
// Files. Each file part is streamed to its own file in a new directory under
// the system temporary directory (mode 0700, files 0600), named `part-<n>`:
// the client's file name is never part of a path. The bytes on disk of all
// uploads in flight are bounded by a disk quota (default 2 GiB): an upload
// that would pass it is refused with 503 and Retry-After. The directory is
// deleted when the handler's Task ends, also when it fails or panics, so a
// Task that outlives the handler (Task.spawn) must copy a file it keeps.
//
// Fields. The non-file parts go to `Server.formValue` (the first value of
// each name). Together they hold at most 1 MiB, and a request has at most
// 1,000 parts. `req.body` of a parsed multipart request is "".

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"mime"
	"mime/multipart"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
)

const (
	// csrfMultipartPrefixMax bounds the bytes the CSRF middleware reads of
	// a multipart body while it looks for `__sky_csrf`.
	csrfMultipartPrefixMax int64 = 64 << 10
	// multipartFieldsMax bounds the bytes of all non-file parts.
	multipartFieldsMax int64 = 1 << 20
	// multipartPartsMax bounds the number of parts.
	multipartPartsMax = 1000
	// uploadHeaderName carries a request's upload set to Server.uploads.
	// A header of that name from the client is dropped.
	uploadHeaderName = "X-Sky-Upload-Set"
)

var (
	errUploadQuota   = errors.New("upload disk quota reached")
	errMultipartBad  = errors.New("malformed multipart body")
	errFieldsTooMany = errors.New("too many multipart parts or field bytes")
)

// ── Disk quota ────────────────────────────────────────────────────────

var (
	uploadDiskInUse atomic.Int64
	// uploadDiskQuota is the bytes all uploads in flight may hold on disk.
	uploadDiskQuota atomic.Int64
	// uploadTempRoot is the parent of every upload directory ("": the
	// system temporary directory). Tests set it.
	uploadTempRoot = ""
)

func init() { uploadDiskQuota.Store(2 << 30) }

// reserveDisk takes n bytes of the quota.
func reserveDisk(n int64) bool {
	if uploadDiskInUse.Add(n) > uploadDiskQuota.Load() {
		uploadDiskInUse.Add(-n)
		return false
	}
	return true
}

// ── The shared parse ──────────────────────────────────────────────────

type multipartCtxKey struct{}

// multipartState is one request's multipart parse, started by the CSRF
// middleware or by the handler side, and finished by the handler side.
type multipartState struct {
	body   *limitedBody
	mr     *multipart.Reader
	fields map[string]string
	// fieldBytes / parts count what has been read so far.
	fieldBytes int64
	parts      int
	// pending is a part read but not yet consumed (the first file part the
	// CSRF prefix read met).
	pending *multipart.Part
	// orig is the request body before the parse (the source of body).
	orig io.ReadCloser
}

func multipartBoundary(r *http.Request) (string, bool) {
	_, params, err := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if err != nil {
		return "", false
	}
	b := params["boundary"]
	return b, b != ""
}

func newMultipartState(w http.ResponseWriter, r *http.Request, limit int64) (*multipartState, bool) {
	boundary, ok := multipartBoundary(r)
	if !ok || r.Body == nil {
		return nil, false
	}
	lb := newLimitedBody(w, r.Body, limit)
	return &multipartState{
		body:   lb,
		mr:     multipart.NewReader(lb, boundary),
		fields: map[string]string{},
		orig:   r.Body,
	}, true
}

// readField reads one non-file part into fields.
func (s *multipartState) readField(p *multipart.Part) error {
	room := multipartFieldsMax - s.fieldBytes
	b, err := io.ReadAll(io.LimitReader(p, room+1))
	if err != nil {
		return err
	}
	if int64(len(b)) > room {
		return errFieldsTooMany
	}
	s.fieldBytes += int64(len(b))
	name := p.FormName()
	if _, dup := s.fields[name]; !dup {
		s.fields[name] = string(b)
	}
	return nil
}

// nextPart returns the next part, the pending one first.
func (s *multipartState) nextPart() (*multipart.Part, error) {
	if p := s.pending; p != nil {
		s.pending = nil
		return p, nil
	}
	p, err := s.mr.NextPart()
	if err != nil {
		return nil, err
	}
	s.parts++
	if s.parts > multipartPartsMax {
		return nil, errFieldsTooMany
	}
	return p, nil
}

func isFilePart(p *multipart.Part) bool { return p.FileName() != "" }

// csrfFormToken reads the `__sky_csrf` field of a form post that carries no
// header token, without consuming the body. A url-encoded body is read whole
// (bounded by the largest body limit of any route) and put back. A multipart
// body starts the shared parse: the fields before the first file, at most
// csrfMultipartPrefixMax bytes. It returns the request to hand on (with the
// parse in its context), the token ("" when none), and false when the answer
// is already written (a body too large to hold).
func csrfFormToken(w http.ResponseWriter, r *http.Request) (*http.Request, string, bool) {
	ct := strings.ToLower(r.Header.Get("Content-Type"))
	switch {
	case strings.HasPrefix(ct, "application/x-www-form-urlencoded"):
		if r.Body == nil {
			return r, "", true
		}
		ceiling := maxBodyCeiling()
		if r.ContentLength > ceiling {
			refuseTooLarge(w, bodyPlan{route: routeRef{method: r.Method, pattern: r.URL.Path}, limit: ceiling, builder: "Server.withMaxBody"})
			return r, "", false
		}
		lb := newLimitedBody(w, r.Body, ceiling)
		buf, err := io.ReadAll(lb)
		lb.done()
		if err != nil {
			readBodyErr(w, bodyPlan{route: routeRef{method: r.Method, pattern: r.URL.Path}, limit: ceiling, builder: "Server.withMaxBody"}, err)
			return r, "", false
		}
		r.Body = io.NopCloser(bytes.NewReader(buf))
		vals, _ := parseFormBody(string(buf))
		return r, vals["__sky_csrf"], true
	case strings.HasPrefix(ct, "multipart/form-data"):
		st, ok := newMultipartState(w, r, csrfMultipartPrefixMax)
		if !ok {
			return r, "", true
		}
		tee := &teeBuf{}
		st.body.tee = tee
		token := ""
		for {
			p, err := st.nextPart()
			if err != nil {
				break
			}
			if isFilePart(p) {
				st.pending = p
				break
			}
			if err := st.readField(p); err != nil {
				break
			}
			if p.FormName() == "__sky_csrf" {
				token = st.fields["__sky_csrf"]
				break
			}
		}
		st.body.tee = nil
		st.body.done()
		// Any handler that reads the raw body gets it whole: the bytes read
		// so far, then the rest. The Sky dispatch continues the parse instead.
		r.Body = struct {
			io.Reader
			io.Closer
		}{io.MultiReader(bytes.NewReader(tee.b), st.orig), st.orig}
		if st.body.err != nil {
			// The prefix passed its bound: the parse cannot be continued.
			return r, token, true
		}
		return r.WithContext(context.WithValue(r.Context(), multipartCtxKey{}, st)), token, true
	}
	return r, "", true
}

// parseFormBody parses a url-encoded body (first value of each name).
func parseFormBody(body string) (map[string]string, error) {
	out := map[string]string{}
	vals, err := url.ParseQuery(body)
	for k, v := range vals {
		if len(v) > 0 {
			out[k] = v[0]
		}
	}
	return out, err
}

// ── The handler side ──────────────────────────────────────────────────

// uploadSet is one request's files, kept until its handler's Task ends.
type uploadSet struct {
	dir    string
	files  []any // Upload records
	fields map[string]string
	disk   int64
}

var (
	uploadSetsMu sync.Mutex
	uploadSets   = map[string]*uploadSet{}
)

func newUploadToken() string {
	var b [16]byte
	_, _ = rand.Read(b[:])
	return hex.EncodeToString(b[:])
}

// release deletes the files and gives the quota back.
func (u *uploadSet) release(token string) {
	if u == nil {
		return
	}
	uploadSetsMu.Lock()
	delete(uploadSets, token)
	uploadSetsMu.Unlock()
	if u.dir != "" {
		_ = os.RemoveAll(u.dir)
	}
	uploadDiskInUse.Add(-u.disk)
	u.disk = 0
}

// readMultipart reads the multipart body of a request to an upload route:
// the fields into form, each file to disk. It returns the cleanup that
// deletes the files (call it when the handler's Task has ended) and the
// token Server.uploads reads; ok false: the answer is written.
func readMultipart(w http.ResponseWriter, r *http.Request, p bodyPlan, form map[string]string) (token string, cleanup func(), ok bool) {
	StackGuard()
	st, _ := r.Context().Value(multipartCtxKey{}).(*multipartState)
	if st == nil {
		var made bool
		st, made = newMultipartState(w, r, p.limit)
		if !made {
			refuseBody(w, http.StatusBadRequest, "bad_body", "the multipart body has no boundary", 0)
			return "", func() {}, false
		}
	}
	st.body.setLimit(p.limit)
	if w != nil && st.body.rc == nil {
		st.body.rc = http.NewResponseController(w)
	}
	defer st.body.done()
	set := &uploadSet{}
	token = newUploadToken()
	cleanup = func() { set.release(token) }
	fail := func(err error) (string, func(), bool) {
		StackGuard()
		cleanup()
		switch {
		case errors.Is(err, errUploadQuota):
			refuseBody(w, http.StatusServiceUnavailable, "overloaded",
				"the server's disk quota for uploads in flight is full; retry", 1000)
		case errors.Is(err, errFieldsTooMany):
			refuseBody(w, http.StatusRequestEntityTooLarge, "too_large",
				fmt.Sprintf("the form fields of %s pass their limit of %d parts or %d bytes", p.route, multipartPartsMax, multipartFieldsMax), 0)
		case errors.Is(err, errBodyTooLarge), errors.Is(err, errBodySlow), isTimeoutErr(err):
			readBodyErr(w, p, err)
		default:
			if st.body.err != nil {
				readBodyErr(w, p, st.body.err)
			} else {
				refuseBody(w, http.StatusBadRequest, "bad_body", "the multipart body could not be read", 0)
			}
		}
		return "", func() {}, false
	}
	for {
		part, err := st.nextPart()
		if err == io.EOF {
			break
		}
		if err != nil {
			if st.body.err != nil {
				return fail(st.body.err)
			}
			if errors.Is(err, errFieldsTooMany) {
				return fail(err)
			}
			return fail(errMultipartBad)
		}
		if !isFilePart(part) {
			if err := st.readField(part); err != nil {
				return fail(err)
			}
			continue
		}
		if err := set.saveFile(part); err != nil {
			if st.body.err != nil && !errors.Is(err, errUploadQuota) {
				return fail(st.body.err)
			}
			return fail(err)
		}
	}
	for k, v := range st.fields {
		form[k] = v
	}
	set.fields = st.fields
	uploadSetsMu.Lock()
	uploadSets[token] = set
	uploadSetsMu.Unlock()
	return token, cleanup, true
}

// saveFile streams one file part to disk under the quota.
func (u *uploadSet) saveFile(part *multipart.Part) error {
	if u.dir == "" {
		dir, err := os.MkdirTemp(uploadTempRoot, "sky-upload-")
		if err != nil {
			return err
		}
		u.dir = dir
	}
	name := filepath.Join(u.dir, fmt.Sprintf("part-%d", len(u.files)+1))
	f, err := os.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600) // #nosec G304 -- a temp file name the runtime created
	if err != nil {
		return err
	}
	var size int64
	buf := make([]byte, 32<<10)
	for {
		n, rerr := part.Read(buf)
		if n > 0 {
			if !reserveDisk(int64(n)) {
				_ = f.Close()
				return errUploadQuota
			}
			u.disk += int64(n)
			if _, werr := f.Write(buf[:n]); werr != nil {
				_ = f.Close()
				return werr
			}
			size += int64(n)
		}
		if rerr == io.EOF {
			break
		}
		if rerr != nil {
			_ = f.Close()
			return rerr
		}
	}
	if err := f.Close(); err != nil {
		return err
	}
	u.files = append(u.files, map[string]any{
		"field":       part.FormName(),
		"filename":    part.FileName(),
		"contentType": part.Header.Get("Content-Type"),
		"size":        int(size),
		"path":        name,
	})
	return nil
}

// Server_uploads : Request -> List Upload
//
// The files of a multipart request to an upload route, in the order they
// came; [] for any other request, and after the handler's Task has ended
// (the files are deleted then).
func Server_uploads(req any) any {
	r, ok := asSkyRequest(req)
	if !ok {
		return []any{}
	}
	tok := ""
	for k, v := range r.Headers {
		if strings.EqualFold(k, uploadHeaderName) {
			tok, _ = v.(string)
		}
	}
	if tok == "" {
		return []any{}
	}
	uploadSetsMu.Lock()
	set := uploadSets[tok]
	uploadSetsMu.Unlock()
	if set == nil {
		return []any{}
	}
	return append([]any(nil), set.files...)
}

// requestFormFields is the form of a request as Server.formValue reads it.
// A handler written in Sky receives the request as the typed `Request`
// record, which has no form field: the parsed form (SkyRequest.Form) is lost
// on the way, so Server.formValue answered "" for every typed handler. The
// fields are recovered from what the record keeps: the upload set of a
// multipart request (its header token), else a url-encoded body.
func requestFormFields(r SkyRequest) map[string]string {
	if len(r.Form) > 0 {
		return r.Form
	}
	for k, v := range r.Headers {
		if strings.EqualFold(k, uploadHeaderName) {
			tok, _ := v.(string)
			uploadSetsMu.Lock()
			set := uploadSets[tok]
			uploadSetsMu.Unlock()
			if set != nil {
				return set.fields
			}
			return nil
		}
	}
	if r.Body == "" {
		return nil
	}
	ct := ""
	for k, v := range r.Headers {
		if strings.EqualFold(k, "Content-Type") {
			ct, _ = v.(string)
		}
	}
	ct = strings.ToLower(strings.TrimSpace(ct))
	if ct != "" && !strings.HasPrefix(ct, "application/x-www-form-urlencoded") {
		return nil
	}
	m, _ := parseFormBody(r.Body)
	return m
}
