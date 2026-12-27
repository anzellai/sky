//go:build !js

package rt

import (
	"image"
	"image/color"
	"os"
	"strings"
	"testing"

	xdraw "golang.org/x/image/draw"
)

// #503: a 90-byte GIF with an 8448 x 7673 logical screen and two 2 x 2
// frames. Resizing it read every one of the 130 million composed pixels
// about four times through CatmullRom's wide kernel (7-14 s per fuzz input).
// The pre-reduction makes CatmullRom read at most 4 x 4 times the target.
func TestImageScaleBoundsKernelInputIssue503(t *testing.T) {
	kx, ky := imageReduceFactors(8448, 7673, 16, 15)
	rw, rh := (8448+kx-1)/kx, (7673+ky-1)/ky
	if rw > 4*16 || rh > 4*15 || rw < 2*16 || rh < 2*15 {
		t.Fatalf("reduced to %dx%d for a 16x15 target, want 2-4 times the target", rw, rh)
	}
	if kx, ky := imageReduceFactors(30, 30, 16, 16); kx != 1 || ky != 1 {
		t.Fatalf("a small downscale is not pre-reduced: got %d,%d", kx, ky)
	}
	// The fuzz seed of the issue exists (FuzzImage runs it on every go test).
	seed, err := os.ReadFile("testdata/fuzz/FuzzImage/618f414e523c4d35")
	if err != nil {
		t.Fatalf("the #503 fuzz seed is missing: %v", err)
	}
	if !strings.Contains(string(seed), "NETSCAPE2.0") {
		t.Fatal("the #503 fuzz seed is not the GIF from the issue")
	}
}

// #503: the reproduction from the issue is refused before any frame is
// composed, as screen_not_covered, by every operation that decodes.
func TestImageGifScreenCoverIssue503(t *testing.T) {
	in := "GIF89a\x00!\xf9\x1d\x00\x00\x00!\xff\vNETSCAPE2.0\x03\x01\x00\x00\x00!\x9d\x04\x00\x05\x00\x00\x00,\x00\x00\x00\x00\x02\x00\x02\x00\x80\x00\xff\xf7\xff\xff\xff\x02\x02\x84Q\x00!\xf9\x04\x00\x05\x00\x00\x00,\xff\xff\xff\xf5\x02\x00\x02\x00\x80\x00\x00\x00\xff\xff\xff\x02\x02\x84Q\x00"
	for _, format := range []string{"preserve", "png", "jpeg", "gif", "webpLossless"} {
		if code := imageDomainCode(t, forceImageTask(t, Image_resize(format, 80, 16, 16, in))); code != imageCodeScreenNotCovered {
			t.Fatalf("resize %s: code %q, want %s", format, code, imageCodeScreenNotCovered)
		}
	}
	if code := imageDomainCode(t, forceImageTask(t, Image_toAlpha(255, 255, 255, in))); code != imageCodeScreenNotCovered {
		t.Fatalf("toAlpha: code %q", code)
	}
	// dimensions and frames read the header only and never refuse.
	if got := okInt(t, forceImageTask(t, Image_frames(in))); got != 2 {
		t.Fatalf("frames = %d, want 2", got)
	}
}

// The coverage limit at its edges: a screen up to 16 megapixels is never
// refused; above it, a first frame of 1/64 of the screen is enough, less is
// refused; a first frame off the screen covers nothing.
func TestImageGifScreenCoverEdges(t *testing.T) {
	scan := func(w, h int, r image.Rectangle) *gifScanResult {
		return &gifScanResult{width: w, height: h, frames: []gifFrameInfo{{rect: r}}}
	}
	lim := gifScanLimits{screenCover: true}
	if bad := gifCheckCover("t", scan(4000, 4000, image.Rect(0, 0, 1, 1)), lim); bad != nil {
		t.Fatal("a 16 megapixel screen was refused")
	}
	if bad := gifCheckCover("t", scan(8000, 4000, image.Rect(0, 0, 1000, 500)), lim); bad != nil {
		t.Fatal("a first frame of 1/64 of the screen was refused")
	}
	if bad := gifCheckCover("t", scan(8000, 4000, image.Rect(0, 0, 1000, 499)), lim); bad == nil {
		t.Fatal("a first frame under 1/64 of the screen was accepted")
	}
	if bad := gifCheckCover("t", scan(8000, 4000, image.Rect(9000, 0, 9500, 4000)), lim); bad == nil {
		t.Fatal("a first frame off the screen was accepted")
	}
	if bad := gifCheckCover("t", scan(8000, 4000, image.Rect(0, 0, 1, 1)), gifScanLimits{}); bad != nil {
		t.Fatal("the check ran with screenCover off (frames must never refuse)")
	}
}

// The pre-reduced downscale gives the picture a direct CatmullRom gives.
func TestImageScaleMatchesDirectKernel(t *testing.T) {
	src := image.NewNRGBA(image.Rect(0, 0, 640, 480))
	for y := 0; y < 480; y++ {
		for x := 0; x < 640; x++ {
			src.SetNRGBA(x, y, color.NRGBA{R: uint8(x * 255 / 639), G: uint8(y * 255 / 479), B: uint8((x + y) % 256 / 2), A: uint8(128 + x%128)})
		}
	}
	got := imageScale(src, 40, 30)
	want := image.NewRGBA(image.Rect(0, 0, 40, 30))
	xdraw.CatmullRom.Scale(want, want.Bounds(), src, src.Bounds(), xdraw.Over, nil)
	for i := range got.Pix {
		d := int(got.Pix[i]) - int(want.Pix[i])
		if d < -6 || d > 6 {
			t.Fatalf("byte %d: pre-reduced %d, direct %d", i, got.Pix[i], want.Pix[i])
		}
	}
	// A source that is not NRGBA / RGBA takes the draw.Draw path.
	gray := image.NewGray(image.Rect(0, 0, 400, 400))
	for i := range gray.Pix {
		gray.Pix[i] = 200
	}
	g := imageScale(gray, 10, 10)
	if c := g.RGBAAt(5, 5); c.R != 200 || c.A != 255 {
		t.Fatalf("gray downscale: %v", c)
	}
}

// opaqueImage hides the concrete type, so trim and toAlpha take their
// per-pixel path; the NRGBA fast path must give the same bytes.
type opaqueImage struct{ image.Image }

func TestImageEditFastPathsMatchGenericIssue503(t *testing.T) {
	src := image.NewNRGBA(image.Rect(0, 0, 30, 20))
	for y := 0; y < 20; y++ {
		for x := 0; x < 30; x++ {
			c := color.NRGBA{R: 255, G: 255, B: 255, A: 255}
			if x > 5 && x < 20 && y > 3 && y < 15 {
				c = color.NRGBA{R: uint8(x * 9), G: uint8(y * 11), B: 40, A: uint8(100 + x)}
			}
			src.SetNRGBA(x, y, c)
		}
	}
	for _, img := range []image.Image{src} {
		fast, slow := &trimBox{t: 250}, &trimBox{t: 250}
		fast.add(img)
		slow.add(opaqueImage{img})
		if *fast != *slow {
			t.Fatalf("trim box: fast %+v, generic %+v", *fast, *slow)
		}
	}
}
