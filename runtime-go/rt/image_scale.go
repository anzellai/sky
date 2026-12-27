// Package rt — Std.Image downscale work bound.
//
// draw.CatmullRom widens its kernel with the scale ratio, so a downscale
// reads every source pixel about four times per axis, through a slow
// per-pixel path for any source that is not *image.RGBA. A 100 megapixel
// image (the decode limit, image_limits.go) then cost about a second per
// resize, and a GIF whose logical screen is huge but whose frames are 2 x 2
// pixels (90 bytes of input, issue #503) cost seconds of CPU for every call.
//
// imageScale first reduces the source by whole factors with a box average
// (one pass over the pixels, premultiplied, so a transparent pixel adds no
// colour), to between two and four times the target size, then runs
// CatmullRom on that. The work is one read of each source pixel, so the
// decode limits bound the time as well as the memory.
//
//go:build !js

package rt

import (
	"image"
	"image/draw"

	xdraw "golang.org/x/image/draw"
)

// imageScale scales src to tw x th (both positive) with CatmullRom, after a
// box pre-reduction when src is at least four times the target on an axis.
func imageScale(src image.Image, tw, th int) *image.RGBA {
	b := src.Bounds()
	kx, ky := imageReduceFactors(b.Dx(), b.Dy(), tw, th)
	from := src
	if kx > 1 || ky > 1 {
		from = imageBoxReduce(src, kx, ky)
	}
	dst := image.NewRGBA(image.Rect(0, 0, tw, th))
	xdraw.CatmullRom.Scale(dst, dst.Bounds(), from, from.Bounds(), xdraw.Over, nil)
	return dst
}

// imageReduceFactors are the whole factors of the box pre-reduction: the
// largest that keep the reduced image at least twice the target on each axis,
// so CatmullRom reads at most four times the target pixels per axis.
func imageReduceFactors(sw, sh, tw, th int) (int, int) {
	return max(sw/(2*tw), 1), max(sh/(2*th), 1)
}

// imageBoxReduce averages each kx x ky block of src (premultiplied alpha)
// into one pixel. A block cut by the right or bottom edge averages the pixels
// it has.
func imageBoxReduce(src image.Image, kx, ky int) *image.RGBA {
	b := src.Bounds()
	sw, sh := b.Dx(), b.Dy()
	ow, oh := (sw+kx-1)/kx, (sh+ky-1)/ky
	// Read rows as premultiplied RGBA bytes. *image.NRGBA is premultiplied
	// on the fly; *image.RGBA is read as it is; any other type is drawn into
	// one RGBA buffer first (image/draw has fast paths for the decoder types).
	var nrgba *image.NRGBA
	var rgba *image.RGBA
	switch s := src.(type) {
	case *image.NRGBA:
		nrgba = s
	case *image.RGBA:
		rgba = s
	default:
		rgba = image.NewRGBA(image.Rect(0, 0, sw, sh))
		draw.Draw(rgba, rgba.Rect, src, b.Min, draw.Src)
		b = rgba.Rect
	}
	out := image.NewRGBA(image.Rect(0, 0, ow, oh))
	acc := make([]uint64, 4*ow)
	cnt := make([]uint64, ow)
	for oy := 0; oy < oh; oy++ {
		clear(acc)
		clear(cnt)
		y0 := oy * ky
		y1 := min(y0+ky, sh)
		for y := y0; y < y1; y++ {
			var row []uint8
			if nrgba != nil {
				row = nrgba.Pix[nrgba.PixOffset(b.Min.X, b.Min.Y+y):][:4*sw]
			} else {
				row = rgba.Pix[rgba.PixOffset(b.Min.X, b.Min.Y+y):][:4*sw]
			}
			for ox := 0; ox < ow; ox++ {
				x0 := ox * kx
				x1 := min(x0+kx, sw)
				var r, g, bl, a uint64
				px := row[4*x0 : 4*x1]
				for i := 0; i+3 < len(px); i += 4 {
					pa := uint64(px[i+3])
					pr, pg, pb := uint64(px[i]), uint64(px[i+1]), uint64(px[i+2])
					if nrgba != nil && pa != 255 {
						// Premultiply, at 8 bits.
						pr, pg, pb = (pr*pa+127)/255, (pg*pa+127)/255, (pb*pa+127)/255
					}
					r += pr
					g += pg
					bl += pb
					a += pa
				}
				q := acc[4*ox : 4*ox+4 : 4*ox+4]
				q[0] += r
				q[1] += g
				q[2] += bl
				q[3] += a
				cnt[ox] += uint64(x1 - x0)
			}
		}
		dst := out.Pix[out.PixOffset(0, oy):][:4*ow]
		for ox := 0; ox < ow; ox++ {
			n := cnt[ox]
			q := acc[4*ox : 4*ox+4 : 4*ox+4]
			d := dst[4*ox : 4*ox+4 : 4*ox+4]
			d[0] = uint8((q[0] + n/2) / n)
			d[1] = uint8((q[1] + n/2) / n)
			d[2] = uint8((q[2] + n/2) / n)
			d[3] = uint8((q[3] + n/2) / n)
		}
	}
	return out
}
