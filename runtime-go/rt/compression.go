// Package rt — Std.Compression runtime kernels.
//
// v0.15.47 stdlib batch (#380): gzip (compress/gzip) +
// zstd (klauspost/compress/zstd). Both operate on raw bytes
// (Sky.Core.Bytes alias = String), so kernels read the input as a
// Go string and return Ok[string] / Err[Error].
package rt

import (
	"bytes"
	"compress/gzip"
	"errors"
	"fmt"
	"io"
	"strconv"
	"strings"

	"github.com/klauspost/compress/zstd"
)

// Compression_gzip implements:
//
//	Std.Compression.gzip : Bytes -> Task Error Bytes
func Compression_gzip(inputArg any) any {
	return func() any {
		in := asBytesString(inputArg)
		var buf bytes.Buffer
		w := gzip.NewWriter(&buf)
		if _, err := w.Write([]byte(in)); err != nil {
			_ = w.Close()
			return Err[any, any](ErrFfi(fmt.Sprintf("compression.gzip: %v", err)))
		}
		if err := w.Close(); err != nil {
			return Err[any, any](ErrFfi(fmt.Sprintf("compression.gzip close: %v", err)))
		}
		return Ok[any, any](buf.String())
	}
}

// compressionDefaultMaxBytes bounds what gunzip and zstdDecompress write
// out (v0.32.6): 64 MiB. A small input can expand without bound (a
// "decompression bomb"), so the reader stops one byte past the cap and the
// call fails with InvalidInput, domain "compression", code "TooLarge".
// `Compression.gunzipWith { maxBytes }` names another cap.
const compressionDefaultMaxBytes = 64 << 20

// compressionTooLarge is the refusal of an output over the cap.
func compressionTooLarge(op string, limit int64) any {
	f := DomainFailure{Domain: "compression", Code: "TooLarge", RetryAfterMs: -1}.
		With("op", op).
		With("maxBytes", strconv.FormatInt(limit, 10))
	return Err[any, any](ErrDomain(errKindInvalidInput, fmt.Sprintf(
		"compression.%s: the output is larger than %d bytes. "+
			"Use Compression.gunzipWith { maxBytes = n } to name a higher limit", op, limit), f))
}

// readBounded reads r up to limit bytes. over is true when r holds more.
// It reads limit+1 bytes at most, so a bomb never grows past the cap.
func readBounded(r io.Reader, limit int64) (out []byte, over bool, err error) {
	var buf bytes.Buffer
	n, err := buf.ReadFrom(io.LimitReader(r, limit+1))
	if err != nil {
		return nil, false, err
	}
	if n > limit {
		return nil, true, nil
	}
	return buf.Bytes(), false, nil
}

// gunzipBounded is gunzip with an output cap.
func gunzipBounded(op, in string, limit int64) any {
	r, err := gzip.NewReader(strings.NewReader(in))
	if err != nil {
		return Err[any, any](ErrInvalidInput("compression." + op + ": " + err.Error()))
	}
	defer r.Close()
	out, over, err := readBounded(r, limit)
	if err != nil {
		return Err[any, any](ErrInvalidInput("compression." + op + ": " + err.Error()))
	}
	if over {
		return compressionTooLarge(op, limit)
	}
	return Ok[any, any](string(out))
}

// Compression_gunzip implements:
//
//	Std.Compression.gunzip : Bytes -> Task Error Bytes
//
// The output is capped at compressionDefaultMaxBytes.
func Compression_gunzip(inputArg any) any {
	return func() any {
		return gunzipBounded("gunzip", asBytesString(inputArg), compressionDefaultMaxBytes)
	}
}

// Compression_gunzipWith implements the kernel of:
//
//	Std.Compression.gunzipWith : { maxBytes : Int } -> Bytes -> Task Error Bytes
//
// The Sky wrapper passes `maxBytes` as a plain Int. A limit below 1 is
// InvalidInput.
func Compression_gunzipWith(maxBytesArg, inputArg any) any {
	return func() any {
		limit := int64(AsInt(maxBytesArg))
		if limit < 1 {
			return Err[any, any](ErrInvalidInput(fmt.Sprintf(
				"Compression.gunzipWith: maxBytes must be 1 or more, got %d", limit)))
		}
		return gunzipBounded("gunzipWith", asBytesString(inputArg), limit)
	}
}

// Compression_zstdCompress implements:
//
//	Std.Compression.zstdCompress : Bytes -> Task Error Bytes
func Compression_zstdCompress(inputArg any) any {
	return func() any {
		in := asBytesString(inputArg)
		enc, err := zstd.NewWriter(nil)
		if err != nil {
			return Err[any, any](ErrFfi("compression.zstd encoder: " + err.Error()))
		}
		out := enc.EncodeAll([]byte(in), make([]byte, 0, len(in)/2+128))
		_ = enc.Close()
		return Ok[any, any](string(out))
	}
}

// Compression_zstdDecompress implements:
//
//	Std.Compression.zstdDecompress : Bytes -> Task Error Bytes
//
// The output is capped at compressionDefaultMaxBytes, and the decoder's own
// memory and window are bounded by the same value, so a frame that declares a
// huge window is refused before it allocates one.
func Compression_zstdDecompress(inputArg any) any {
	return func() any {
		StackGuard()
		in := asBytesString(inputArg)
		// NB: empty input decodes to "" (a zero-frame stream). This is
		// REQUIRED for the empty round-trip: zstdCompress "" returns ""
		// (EncodeAll of empty is empty), so zstdDecompress "" must be Ok "".
		// gunzip "" -> Err only because gzip has a mandatory frame header.
		if in == "" {
			return Ok[any, any]("")
		}
		limit := int64(compressionDefaultMaxBytes)
		dec, err := zstd.NewReader(strings.NewReader(in),
			zstd.WithDecoderMaxMemory(uint64(limit)),
			zstd.WithDecoderMaxWindow(uint64(limit)),
			zstd.WithDecoderConcurrency(1))
		if err != nil {
			return Err[any, any](ErrFfi("compression.zstd decoder: " + err.Error()))
		}
		defer dec.Close()
		out, over, err := readBounded(dec, limit)
		if err != nil {
			if errors.Is(err, zstd.ErrDecoderSizeExceeded) || errors.Is(err, zstd.ErrWindowSizeExceeded) {
				return compressionTooLarge("zstdDecompress", limit)
			}
			return Err[any, any](ErrInvalidInput("compression.zstd: " + err.Error()))
		}
		if over {
			return compressionTooLarge("zstdDecompress", limit)
		}
		return Ok[any, any](string(out))
	}
}

// asBytesString coerces any Sky value to a Go string. Bytes alias =
// String in Sky-side, so the input is always already string-shaped
// (or coercible via fmt.%v).
func asBytesString(v any) string {
	if v == nil {
		return ""
	}
	if s, ok := v.(string); ok {
		return s
	}
	return fmt.Sprintf("%v", stackShallow(v))
}
