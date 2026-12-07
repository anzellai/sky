//go:build js

package rt

// Server_uploads : Request -> List Upload
//
// A browser client receives no multipart request: always [] (uploads.go).
func Server_uploads(_ any) any { return []any{} }

// requestFormFields: a browser client parses no request form.
func requestFormFields(r SkyRequest) map[string]string { return r.Form }
