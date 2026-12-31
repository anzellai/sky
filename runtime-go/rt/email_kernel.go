//go:build !js

// Package rt — Std.Email runtime kernels.
//
// v0.15.47 stdlib batch (#380): provider-abstract email send for
// Resend, AWS SES, SendGrid, and raw SMTP.
//
// Production-mode networking is real: Resend, SendGrid, SES (REST
// API v2) over HTTPS; SMTP via Go's net/smtp.
//
// Test mode (SKY_EMAIL_DRY_RUN=1) short-circuits every provider
// and returns a synthetic ID — used in CI and the Sky.Test
// fixtures so tests don't depend on third-party services.
package rt

import (
	"bytes"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/smtp"
	"os"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"time"
)

// emailDryRun reports SKY_EMAIL_DRY_RUN=1, never in production: a production
// process refuses to start with it set (prod_refusals.go), and this check
// keeps a send real even if that refusal were bypassed.
func emailDryRun() bool {
	return os.Getenv("SKY_EMAIL_DRY_RUN") == "1" && !productionFromEnv()
}

// Email_send implements:
//
//	Std.Email.send : EmailProvider -> EmailMessage -> Task Error String
func Email_send(providerArg, msgArg any) any {
	spaForgeKernel("Email_send")
	return func() any {
		if emailDryRun() {
			return Ok[any, any]("dry-run-" + emailGenID())
		}
		msg := readEmailMessage(msgArg)
		if msg.From == "" {
			return Err[any, any](ErrInvalidInput("email.send: from required"))
		}
		if len(msg.To) == 0 {
			return Err[any, any](ErrInvalidInput("email.send: at least one recipient required"))
		}
		if problem := checkEmailHeaders(msg.Headers); problem != "" {
			return Err[any, any](ErrInvalidInput("email.send: " + problem))
		}

		// Provider is a Sky ADT — Resend/Ses/SendGrid/Smtp.
		tag, args := readEmailProvider(providerArg)
		if tag != "Resend" && tag != "SendGrid" && tag != "Ses" && tag != "Smtp" {
			return Err[any, any](ErrInvalidInput("email.send: unknown provider tag " + tag))
		}
		// A Task.timeout deadline refuses the send once it has passed, and
		// stops an HTTP provider's request at the deadline (emailDoJSONRaw
		// sends it with skyCallContext). SMTP has no request context: it is
		// refused here and otherwise runs to its own end.
		if r := skyDeadlineRefusal("Email.send"); r != nil {
			return r
		}
		var r any
		switch tag {
		case "Resend":
			r = sendResend(credentialOf(args, 0), msg)
		case "SendGrid":
			r = sendSendGrid(credentialOf(args, 0), msg)
		case "Ses":
			r = sendSes(args[0], msg)
		default:
			r = sendSmtp(args[0], msg)
		}
		if res, ok := r.(SkyResult[any, any]); ok && res.Tag != 0 {
			if d := skyDeadlinePassed("Email.send"); d != nil {
				return d
			}
		}
		return r
	}
}

// emailMsg mirrors the Sky-side EmailMessage record.
type emailMsg struct {
	From, Subject, TextBody, HtmlBody, ReplyTo string
	To, Cc, Bcc                                []string
	Attachments                                []emailAttachment
	// Headers is every custom header field, in the order the message's
	// `headers : List Header` lists them, flattened out of their groups.
	Headers []emailHeader
}

type emailAttachment struct {
	Filename, MimeType, Content string
}

// emailHeader is one custom header field. On the Sky side a `Header` is the
// opaque ADT `HeaderGroup keys [HeaderField name value]`, built only by `Email.header` (which
// validates) or `Email.listUnsubscribe` (which is total and sanitises), so a
// message cannot hold an unsafe header. [checkEmailHeaders] checks again here.
type emailHeader struct {
	Name, Value string
}

// readEmailHeaders flattens `headers : List Header` into its fields. A message
// built before the field existed (a record with no `headers`) reads as none.
func readEmailHeaders(v any) []emailHeader {
	var out []emailHeader
	for _, h := range AsList(v) {
		_, fields := reflectExtractCtor(h)
		if len(fields) < 2 {
			continue
		}
		// Each field is `HeaderField name value`.
		for _, f := range AsList(fields[1]) {
			_, nv := reflectExtractCtor(f)
			out = append(out, emailHeader{Name: strOf(nv, 0), Value: strOf(nv, 1)})
		}
	}
	return out
}

// emailCoreHeaders are the fields Std.Email writes itself. A custom header may
// never set one: a second `Bcc` or `From` would change who receives the mail
// or who it claims to come from. (`List-Unsubscribe` and
// `List-Unsubscribe-Post` are refused by `Email.header` too, but only so that
// they go through `Email.listUnsubscribe`, which builds them; they are allowed
// here.)
var emailCoreHeaders = map[string]bool{
	"from": true, "to": true, "cc": true, "bcc": true, "subject": true,
	"reply-to": true, "sender": true, "date": true, "message-id": true,
	"content-type": true, "content-transfer-encoding": true, "mime-version": true,
}

// emailFieldName reports whether s is an RFC 5322 field name: one or more
// printable ASCII characters (33 to 126) other than ':'.
func emailFieldName(s string) bool {
	if s == "" {
		return false
	}
	for i := 0; i < len(s); i++ {
		if c := s[i]; c < 33 || c > 126 || c == ':' {
			return false
		}
	}
	return true
}

// checkEmailHeaders returns "" when every header is safe to send, or a message
// naming the first one that is not. It is the run-time half of the guarantee
// `Email.header` gives at construction: a Header that reached the kernel some
// other way still cannot inject a header line or override a core field.
func checkEmailHeaders(hs []emailHeader) string {
	for _, h := range hs {
		if !emailFieldName(h.Name) {
			return fmt.Sprintf("header name %q is not an RFC 5322 field name", h.Name)
		}
		if emailCoreHeaders[strings.ToLower(h.Name)] {
			return "header " + h.Name + " is set by Std.Email itself and cannot be a custom header"
		}
		if strings.ContainsAny(h.Value, "\r\n\x00") {
			return "header " + h.Name + " has a CR, LF or NUL in its value"
		}
	}
	return ""
}

// emailHeadersJSON is the `headers` object of the HTTP providers. Values are
// RFC 2047 encoded exactly as the MIME path writes them, so every provider
// sends the same header text.
func emailHeadersJSON(hs []emailHeader) map[string]string {
	out := make(map[string]string, len(hs))
	for _, h := range hs {
		out[h.Name] = emailHeaderValue(h.Value)
	}
	return out
}

func readEmailMessage(arg any) emailMsg {
	return emailMsg{
		From:        fmt.Sprintf("%v", stackShallow(recordField(arg, "From", "from"))),
		Subject:     fmt.Sprintf("%v", stackShallow(recordField(arg, "Subject", "subject"))),
		TextBody:    fmt.Sprintf("%v", stackShallow(recordField(arg, "TextBody", "textBody"))),
		HtmlBody:    fmt.Sprintf("%v", stackShallow(recordField(arg, "HtmlBody", "htmlBody"))),
		ReplyTo:     fmt.Sprintf("%v", stackShallow(recordField(arg, "ReplyTo", "replyTo"))),
		To:          asStringList(recordField(arg, "To", "to")),
		Cc:          asStringList(recordField(arg, "Cc", "cc")),
		Bcc:         asStringList(recordField(arg, "Bcc", "bcc")),
		Attachments: readAttachments(recordField(arg, "Attachments", "attachments")),
		Headers:     readEmailHeaders(recordField(arg, "Headers", "headers")),
	}
}

func asStringList(v any) []string {
	items := AsList(v)
	out := make([]string, len(items))
	for i, it := range items {
		out[i] = fmt.Sprintf("%v", stackShallow(it))
	}
	return out
}

func readAttachments(v any) []emailAttachment {
	items := AsList(v)
	out := make([]emailAttachment, len(items))
	for i, it := range items {
		out[i] = emailAttachment{
			Filename: fmt.Sprintf("%v", stackShallow(recordField(it, "Filename", "filename"))),
			MimeType: fmt.Sprintf("%v", stackShallow(recordField(it, "MimeType", "mimeType"))),
			Content:  asBytesString(recordField(it, "Content", "content")),
		}
	}
	return out
}

// readEmailProvider extracts the ADT tag + args.
func readEmailProvider(v any) (string, []any) {
	// SkyADT with Tag + Fields layout
	if a, ok := v.(SkyADT); ok {
		// Prefer SkyName when populated (codegen sets it); fall back
		// to a numeric tag mapping for runtime-constructed values.
		if a.SkyName != "" {
			return a.SkyName, a.Fields
		}
		return emailProviderTagName(a.Tag), a.Fields
	}
	// Reflect fallback: any struct with .Tag/.SkyName/.Fields.
	return reflectExtractCtor(v)
}

// reflectExtractCtor uses reflect to pull (SkyName, Fields) off any
// ADT-shaped struct value. Used for foreign-typed values we don't
// statically know about.
func reflectExtractCtor(v any) (string, []any) {
	if v == nil {
		return "", nil
	}
	rv := reflect.ValueOf(v)
	for rv.Kind() == reflect.Pointer {
		if rv.IsNil() {
			return "", nil
		}
		rv = rv.Elem()
	}
	if !rv.IsValid() || rv.Kind() != reflect.Struct {
		return "", nil
	}
	skyName := ""
	if f := rv.FieldByName("SkyName"); f.IsValid() && f.Kind() == reflect.String {
		skyName = f.String()
	}
	var fields []any
	if f := rv.FieldByName("Fields"); f.IsValid() && f.Kind() == reflect.Slice {
		fields = make([]any, f.Len())
		for i := 0; i < f.Len(); i++ {
			fields[i] = f.Index(i).Interface()
		}
	}
	if skyName == "" {
		if f := rv.FieldByName("Tag"); f.IsValid() && f.CanInt() {
			skyName = emailProviderTagName(int(f.Int()))
		}
	}
	return skyName, fields
}

// emailProviderTagName maps the integer Tag from a SkyADT back to
// the constructor name. The ordering follows the Sky-side declaration
// order: Resend | Ses | SendGrid | Smtp.
func emailProviderTagName(tag int) string {
	switch tag {
	case 0:
		return "Resend"
	case 1:
		return "Ses"
	case 2:
		return "SendGrid"
	case 3:
		return "Smtp"
	default:
		return ""
	}
}

// credentialOf reads a credential argument (an API key): a Secret since
// v0.33.0, unwrapped here and nowhere else. `%v` of a Secret is its redacted
// form, so strOf would send "<secret>" as the key.
func credentialOf(args []any, i int) string {
	if i < 0 || i >= len(args) {
		return ""
	}
	return secretReveal(args[i])
}

func strOf(args []any, i int) string {
	if i < 0 || i >= len(args) {
		return ""
	}
	return fmt.Sprintf("%v", stackShallow(args[i]))
}

func emailGenID() string {
	b := [8]byte{}
	now := time.Now().UnixNano()
	for i := 0; i < 8; i++ {
		b[i] = byte(now >> (i * 8))
	}
	return hex.EncodeToString(b[:])
}

// ──────────────────── Resend ────────────────────

func sendResend(apiKey string, m emailMsg) any {
	if apiKey == "" {
		return Err[any, any](ErrInvalidInput("email.send/Resend: empty API key"))
	}
	body := map[string]any{
		"from":    m.From,
		"to":      m.To,
		"subject": m.Subject,
	}
	if len(m.Cc) > 0 {
		body["cc"] = m.Cc
	}
	if len(m.Bcc) > 0 {
		body["bcc"] = m.Bcc
	}
	if m.TextBody != "" {
		body["text"] = m.TextBody
	}
	if m.HtmlBody != "" {
		body["html"] = m.HtmlBody
	}
	if m.ReplyTo != "" {
		body["reply_to"] = m.ReplyTo
	}
	if len(m.Attachments) > 0 {
		// `content_type` was missing, so Resend had to sniff the bytes and a
		// PDF could arrive as application/octet-stream. The base64 body is
		// shared with the other providers via `emailAttachmentsJSON`; Resend
		// takes no `disposition`.
		body["attachments"] = emailAttachmentsJSON(m.Attachments, "content_type", "")
	}
	if len(m.Headers) > 0 {
		body["headers"] = emailHeadersJSON(m.Headers)
	}
	resp, err := emailDoJSON("POST", emailEndpoint("resend", "https://api.resend.com/emails"),
		map[string]string{
			"Authorization": "Bearer " + apiKey,
			"Content-Type":  "application/json",
		}, body)
	if err != nil {
		return Err[any, any](ErrNetwork("email.send/Resend: " + err.Error()))
	}
	id, _ := resp["id"].(string)
	if id == "" {
		id = "resend-" + emailGenID()
	}
	return Ok[any, any](id)
}

// ──────────────────── SendGrid ────────────────────

func sendSendGrid(apiKey string, m emailMsg) any {
	if apiKey == "" {
		return Err[any, any](ErrInvalidInput("email.send/SendGrid: empty API key"))
	}
	personalisations := []map[string]any{
		{
			"to": addrList(m.To),
		},
	}
	if len(m.Cc) > 0 {
		personalisations[0]["cc"] = addrList(m.Cc)
	}
	if len(m.Bcc) > 0 {
		personalisations[0]["bcc"] = addrList(m.Bcc)
	}
	content := []map[string]any{}
	if m.TextBody != "" {
		content = append(content, map[string]any{"type": "text/plain", "value": m.TextBody})
	}
	if m.HtmlBody != "" {
		content = append(content, map[string]any{"type": "text/html", "value": m.HtmlBody})
	}
	body := map[string]any{
		"personalizations": personalisations,
		"from":             map[string]string{"email": m.From},
		"subject":          m.Subject,
		"content":          content,
	}
	if m.ReplyTo != "" {
		body["reply_to"] = map[string]string{"email": m.ReplyTo}
	}
	if len(m.Attachments) > 0 {
		// There was no `attachments` key here at all — the field was decoded
		// for every provider and read by one. SendGrid wants base64 `content`,
		// the MIME type under `type`, and an explicit `disposition`.
		body["attachments"] = emailAttachmentsJSON(m.Attachments, "type", "attachment")
	}
	if len(m.Headers) > 0 {
		// SendGrid v3 takes custom headers as a top-level `headers` object.
		body["headers"] = emailHeadersJSON(m.Headers)
	}
	_, err := emailDoJSON("POST", emailEndpoint("sendgrid", "https://api.sendgrid.com/v3/mail/send"),
		map[string]string{
			"Authorization": "Bearer " + apiKey,
			"Content-Type":  "application/json",
		}, body)
	if err != nil {
		return Err[any, any](ErrNetwork("email.send/SendGrid: " + err.Error()))
	}
	// SendGrid returns 202 with no body; synthesise an id.
	return Ok[any, any]("sendgrid-" + emailGenID())
}

func addrList(xs []string) []map[string]string {
	out := make([]map[string]string, len(xs))
	for i, x := range xs {
		out[i] = map[string]string{"email": x}
	}
	return out
}

// ──────────────────── SES (v2) ────────────────────

func sendSes(cfgArg any, m emailMsg) any {
	region := fmt.Sprintf("%v", stackShallow(recordField(cfgArg, "Region", "region")))
	key := fmt.Sprintf("%v", stackShallow(recordField(cfgArg, "Key", "key")))
	secret := secretReveal(recordField(cfgArg, "Secret", "secret"))
	if region == "" || key == "" || secret == "" {
		return Err[any, any](ErrInvalidInput("email.send/Ses: region+key+secret required"))
	}
	// The region names the host (email.<region>.amazonaws.com): a region
	// that is not a region name ("x.evil.example/") would send the signed
	// request, and the mail, to another host (v0.35.8).
	if !sesRegionValid(region) {
		return Err[any, any](ErrInvalidInput("email.send/Ses: the region is not an AWS region name (for example eu-west-2): " + strconv.Quote(region)))
	}
	body := map[string]any{
		"FromEmailAddress": m.From,
		"Destination": map[string]any{
			"ToAddresses": m.To,
		},
	}
	if len(m.Attachments) > 0 || len(m.Headers) > 0 {
		// SES v2's `Content.Simple` has no attachment field, so this used to
		// drop every attachment silently. `Content.Raw` takes a base64 MIME
		// message — the SAME bytes SMTP sends, so the two transports cannot
		// drift apart in what they carry. `Content.Simple` has no general
		// custom-header field either, so a message with headers goes Raw too.
		body["Content"] = map[string]any{
			"Raw": map[string]any{
				"Data": base64.StdEncoding.EncodeToString(buildEmailMIME(m)),
			},
		}
	} else {
		content := map[string]any{
			"Simple": map[string]any{
				"Subject": map[string]any{"Data": m.Subject, "Charset": "UTF-8"},
				"Body": map[string]any{
					"Text": map[string]any{"Data": m.TextBody, "Charset": "UTF-8"},
				},
			},
		}
		if m.HtmlBody != "" {
			simple := content["Simple"].(map[string]any)
			bodyMap := simple["Body"].(map[string]any)
			bodyMap["Html"] = map[string]any{"Data": m.HtmlBody, "Charset": "UTF-8"}
		}
		body["Content"] = content
	}
	if len(m.Cc) > 0 {
		body["Destination"].(map[string]any)["CcAddresses"] = m.Cc
	}
	if len(m.Bcc) > 0 {
		body["Destination"].(map[string]any)["BccAddresses"] = m.Bcc
	}

	host := "email." + region + ".amazonaws.com"
	payload, _ := json.Marshal(stackShallow(body))
	headers := sesSignV4(host, region, key, secret, payload)
	endpoint := emailEndpoint("ses", "https://"+host+"/v2/email/outbound-emails")
	_, err := emailDoJSONRaw("POST", endpoint, headers, payload)
	if err != nil {
		return Err[any, any](ErrNetwork("email.send/Ses: " + err.Error()))
	}
	return Ok[any, any]("ses-" + emailGenID())
}

// sesSignV4 produces AWS Sig-v4 headers for the SES v2 sendEmail call.
// Minimal implementation — enough to authenticate against `ses` v2.
func sesSignV4(host, region, key, secret string, payload []byte) map[string]string {
	now := time.Now().UTC()
	amzDate := now.Format("20060102T150405Z")
	dateStamp := now.Format("20060102")

	canonicalRequest := strings.Join([]string{
		"POST",
		"/v2/email/outbound-emails",
		"", // no query string
		"content-type:application/json",
		"host:" + host,
		"x-amz-date:" + amzDate,
		"", // canonical headers terminator
		"content-type;host;x-amz-date",
		hexSha256(payload),
	}, "\n")

	credentialScope := strings.Join([]string{dateStamp, region, "ses", "aws4_request"}, "/")
	stringToSign := strings.Join([]string{
		"AWS4-HMAC-SHA256",
		amzDate,
		credentialScope,
		hexSha256([]byte(canonicalRequest)),
	}, "\n")

	kDate := hmacBytes([]byte("AWS4"+secret), []byte(dateStamp))
	kRegion := hmacBytes(kDate, []byte(region))
	kService := hmacBytes(kRegion, []byte("ses"))
	kSigning := hmacBytes(kService, []byte("aws4_request"))
	signature := hex.EncodeToString(hmacBytes(kSigning, []byte(stringToSign)))

	authHeader := "AWS4-HMAC-SHA256 " +
		"Credential=" + key + "/" + credentialScope + ", " +
		"SignedHeaders=content-type;host;x-amz-date, " +
		"Signature=" + signature
	return map[string]string{
		"Content-Type":  "application/json",
		"Host":          host,
		"X-Amz-Date":    amzDate,
		"Authorization": authHeader,
	}
}

func hexSha256(b []byte) string {
	h := sha256.Sum256(b)
	return hex.EncodeToString(h[:])
}

func hmacBytes(key, msg []byte) []byte {
	StackGuard()
	mac := hmac.New(sha256.New, key)
	mac.Write(msg)
	return mac.Sum(nil)
}

// ──────────────────── SMTP ────────────────────

func sendSmtp(cfgArg any, m emailMsg) any {
	host := fmt.Sprintf("%v", stackShallow(recordField(cfgArg, "Host", "host")))
	port := AsInt(recordField(cfgArg, "Port", "port"))
	user := fmt.Sprintf("%v", stackShallow(recordField(cfgArg, "User", "user")))
	pass := secretReveal(recordField(cfgArg, "Pass", "pass"))
	if host == "" || port == 0 {
		return Err[any, any](ErrInvalidInput("email.send/Smtp: host+port required"))
	}
	addr := fmt.Sprintf("%s:%d", host, port)
	var auth smtp.Auth
	if user != "" || pass != "" {
		auth = smtp.PlainAuth("", user, pass, host)
	}
	recipients := append([]string{}, m.To...)
	recipients = append(recipients, m.Cc...)
	recipients = append(recipients, m.Bcc...)

	// The whole message — headers, both bodies, every attachment — is built by
	// `buildEmailMIME` (email_mime.go). This function used to assemble the wire
	// inline and drop three things while doing it: every ATTACHMENT (the field
	// was decoded and then never read), the HTML body whenever a text body was
	// also set, and any header safety — `"Subject: " + m.Subject` let a CRLF in
	// the subject append arbitrary headers.
	wire := buildEmailMIME(m)

	if err := smtp.SendMail(addr, auth, m.From, recipients, wire); err != nil {
		return Err[any, any](ErrNetwork("email.send/Smtp: " + err.Error()))
	}
	return Ok[any, any]("smtp-" + emailGenID())
}

// ──────────────────── HTTP helpers ────────────────────

func emailDoJSON(method, url string, headers map[string]string, body any) (map[string]any, error) {
	payload, err := json.Marshal(stackShallow(body))
	if err != nil {
		return nil, err
	}
	return emailDoJSONRaw(method, url, headers, payload)
}

// emailHTTPClient carries the HTTP email providers' API calls. The call's
// own context bounds it. A runtime transport: strict mode
// (App.withOriginsOnly) does not refuse the providers' own API calls.
var emailHTTPClient = sync.OnceValue(func() *http.Client {
	return newSkyClient(skyClientOptions{Transport: newSkyRuntimeTransport(nil)})
})

func emailDoJSONRaw(method, url string, headers map[string]string, payload []byte) (map[string]any, error) {
	StackGuard()
	// 30 s, or less when a Task.timeout deadline is nearer.
	ctx, cancel := skyCallContext(30 * time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, method, url, bytes.NewReader(payload))
	if err != nil {
		return nil, err
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	// The provider API is reached through skyDialer (http_egress.go), as
	// every outbound client: no metadata address, SKY_HTTP_EGRESS applies.
	resp, err := emailHTTPClient().Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	respBody, _ := io.ReadAll(resp.Body)
	if resp.StatusCode >= 400 {
		return nil, fmt.Errorf("status %d: %s", resp.StatusCode, string(respBody))
	}
	out := map[string]any{}
	_ = json.Unmarshal(respBody, &out)
	return out, nil
}

// emailEndpoint allows tests to override per-provider URLs via env.
//
//	SKY_EMAIL_ENDPOINT_RESEND=http://127.0.0.1:9000/emails
//
// Never in production (v0.33.0): the override would send the provider call,
// API key included, to another host. A production process refuses to start
// with one set (prod_refusals.go), and this ignores it for any provider.
func emailEndpoint(provider, def string) string {
	if productionFromEnv() {
		return def
	}
	env := "SKY_EMAIL_ENDPOINT_" + strings.ToUpper(provider)
	if v := os.Getenv(env); v != "" {
		return v
	}
	return def
}

// sesRegionValid reports an AWS region name: lower-case letters, digits and
// "-", starting with a letter, at most 32 characters.
func sesRegionValid(r string) bool {
	if r == "" || len(r) > 32 || r[0] < 'a' || r[0] > 'z' {
		return false
	}
	for i := 0; i < len(r); i++ {
		c := r[i]
		if (c < 'a' || c > 'z') && (c < '0' || c > '9') && c != '-' {
			return false
		}
	}
	return true
}
