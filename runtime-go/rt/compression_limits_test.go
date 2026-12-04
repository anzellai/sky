package rt

import (
	"bytes"
	"compress/gzip"
	"io"
	"strings"
	"testing"

	"github.com/klauspost/compress/zstd"
)

// bombGzip is a small gzip stream that expands to n zero bytes.
func bombGzip(t *testing.T, n int) string {
	t.Helper()
	var buf bytes.Buffer
	w, _ := gzip.NewWriterLevel(&buf, gzip.BestCompression)
	chunk := make([]byte, 1<<20)
	for written := 0; written < n; written += len(chunk) {
		if _, err := w.Write(chunk); err != nil {
			t.Fatal(err)
		}
	}
	_ = w.Close()
	return buf.String()
}

func bombZstd(t *testing.T, n int) string {
	t.Helper()
	var buf bytes.Buffer
	enc, _ := zstd.NewWriter(&buf, zstd.WithEncoderLevel(zstd.SpeedBestCompression))
	chunk := make([]byte, 1<<20)
	for written := 0; written < n; written += len(chunk) {
		if _, err := enc.Write(chunk); err != nil {
			t.Fatal(err)
		}
	}
	_ = enc.Close()
	return buf.String()
}

func compTask(t *testing.T, task any) SkyResult[any, any] {
	t.Helper()
	return anyTaskInvoke(task)
}

func requireTooLarge(t *testing.T, res SkyResult[any, any]) {
	t.Helper()
	if res.Tag == 0 {
		t.Fatalf("a decompression bomb was accepted: got Ok with %d bytes", len(AsString(res.OkValue)))
	}
	f, ok := DomainOf(res.ErrValue)
	if !ok || f.Domain != "compression" || f.Code != "TooLarge" {
		t.Fatalf("want domain compression / TooLarge, got %#v (ok=%v)", f, ok)
	}
}

func TestGunzipRefusesBombPastDefaultCap(t *testing.T) {
	// A few hundred KiB that expand past the 64 MiB cap. The reader stops one
	// byte past the cap (io.LimitReader), so the output is never built.
	bomb := bombGzip(t, compressionDefaultMaxBytes+(8<<20))
	requireTooLarge(t, compTask(t, Compression_gunzip(bomb)))
}

func TestZstdDecompressRefusesBombPastDefaultCap(t *testing.T) {
	bomb := bombZstd(t, compressionDefaultMaxBytes+(8<<20))
	requireTooLarge(t, compTask(t, Compression_zstdDecompress(bomb)))
}

func TestGunzipWithSmallCap(t *testing.T) {
	data := bombGzip(t, 1<<20)
	requireTooLarge(t, compTask(t, Compression_gunzipWith(1000, data)))
	// Exactly at the cap passes.
	ok := compTask(t, Compression_gunzipWith(1<<20, data))
	if ok.Tag != 0 || len(AsString(ok.OkValue)) != 1<<20 {
		t.Fatalf("gunzipWith at the cap: %#v", ok.ErrValue)
	}
	bad := compTask(t, Compression_gunzipWith(0, data))
	if bad.Tag == 0 {
		t.Fatal("maxBytes 0 was accepted")
	}
}

func TestCompressionRoundTripUnchanged(t *testing.T) {
	in := strings.Repeat("sky compression ", 1000)
	gz := compTask(t, Compression_gzip(in))
	back := compTask(t, Compression_gunzip(gz.OkValue))
	if back.Tag != 0 || AsString(back.OkValue) != in {
		t.Fatalf("gzip round trip: %#v", back.ErrValue)
	}
	zs := compTask(t, Compression_zstdCompress(in))
	zb := compTask(t, Compression_zstdDecompress(zs.OkValue))
	if zb.Tag != 0 || AsString(zb.OkValue) != in {
		t.Fatalf("zstd round trip: %#v", zb.ErrValue)
	}
	empty := compTask(t, Compression_zstdDecompress(""))
	if empty.Tag != 0 || AsString(empty.OkValue) != "" {
		t.Fatal("zstdDecompress \"\" must stay Ok \"\"")
	}
	if g := compTask(t, Compression_gunzip("garbage")); g.Tag == 0 {
		t.Fatal("corrupt gzip accepted")
	}
}

// countingZeros serves up to n zero bytes and counts what it served.
type countingZeros struct{ left, served int64 }

func (c *countingZeros) Read(p []byte) (int, error) {
	if c.left <= 0 {
		return 0, io.EOF
	}
	if int64(len(p)) > c.left {
		p = p[:c.left]
	}
	clear(p)
	c.left -= int64(len(p))
	c.served += int64(len(p))
	return len(p), nil
}

// TestDecompressionStopsReadingAtTheCap: the bounded read pulls at most the
// cap plus one buffer from the decompressor, whatever the stream holds. This
// is what keeps a bomb from being expanded in memory at all.
func TestDecompressionStopsReadingAtTheCap(t *testing.T) {
	src := &countingZeros{left: 256 << 20}
	_, over, err := readBounded(src, 1<<20)
	if err != nil || !over {
		t.Fatalf("over=%v err=%v", over, err)
	}
	if src.served > 2<<20 {
		t.Fatalf("the bounded read pulled %d bytes for a 1 MiB cap", src.served)
	}
}
