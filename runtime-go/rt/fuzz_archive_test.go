package rt

// fuzz_archive_test.go — fuzz targets for the structured-file decoders of
// untrusted input (v0.32.6 P15a1; the contract is in fuzz_helpers_test.go):
// XML (parse, parseWith in HTML mode, parseWithSource), ZIP, xlsx, docx,
// gunzip and zstd, images (JPEG / PNG / GIF / WebP through Std.Image), GIF
// frames and fonts.

import (
	"archive/zip"
	"bytes"
	"compress/gzip"
	"fmt"
	"image"
	"image/color"
	"image/gif"
	"image/png"
	"testing"

	"golang.org/x/image/font/gofont/goregular"
)

// FuzzXml: Std.Xml.parse, parseWith (HTML mode, small limits) and
// parseWithSource. Property: every Ok source span of the root is a slice of
// the input.
func FuzzXml(f *testing.F) {
	for _, s := range []string{
		`<a/>`, `<?xml version="1.0" encoding="ISO-8859-1"?><r a="&#xe9;">t<![CDATA[x]]></r>`,
		`<!DOCTYPE r [<!ENTITY x "y">]><r>&x;</r>`, `<r xmlns:p="urn:p"><p:c p:a="1"/></r>`, `<a><b></a>`,
		`<r>` + string(rune(0xFFFE)) + `</r>`, `<html><body><p>x<br>y</body></html>`, `<?xml version="1.0" encoding="windows-1252"?><r>` + "\x80" + `</r>`,
	} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, s string) {
		if len(s) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Xml_parse", func() { fuzzMustBeResult(t, "Xml_parse", Xml_parse(s)) })
		fuzzAnswer(t, "Xml_parseWith", func() {
			fuzzMustBeResult(t, "Xml_parseWith", Xml_parseWith(true, 1<<16, 64, 4096, 64, s))
		})
		fuzzAnswer(t, "Xml_parseWithSource", func() {
			r := Xml_parseWithSource(s)
			if fuzzMustBeResult(t, "Xml_parseWithSource", r) != 0 {
				return
			}
			root := r.(SkyResult[any, any]).OkValue
			if m, ok := Xml_sourceOf(root).(SkyMaybe[any]); ok && m.Tag == 0 {
				if !bytes.Contains([]byte(s), []byte(m.JustValue.(string))) {
					t.Fatalf("sourceOf the root is not a slice of the input")
				}
			}
			for _, c := range asList(Xml_children(root)) {
				_ = Xml_sourceOf(c)
			}
		})
	})
}

// fuzzZipSeed builds a small archive for a seed.
func fuzzZipSeed(entries ...[2]string) string {
	var buf bytes.Buffer
	w := zip.NewWriter(&buf)
	for _, e := range entries {
		fw, err := w.Create(e[0])
		if err != nil {
			panic(err)
		}
		_, _ = fw.Write([]byte(e[1]))
	}
	if err := w.Close(); err != nil {
		panic(err)
	}
	return buf.String()
}

// FuzzZip: Std.Zip.list, read and readEntry under the default limits.
func FuzzZip(f *testing.F) {
	f.Add(fuzzZipSeed([2]string{"a.txt", "hello"}, [2]string{"d/b.txt", "world"}))
	f.Add(fuzzZipSeed([2]string{"../evil", "x"}))
	f.Add(fuzzZipSeed([2]string{"a", "1"}, [2]string{"a", "2"}))
	f.Add("PK\x05\x06" + string(make([]byte, 18)))
	f.Add("not a zip")
	l := zipDefaultLimits
	f.Fuzz(func(t *testing.T, data string) {
		if len(data) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Zip_list", func() { fuzzMustBeResult(t, "Zip_list", Zip_list(data)) })
		fuzzAnswer(t, "Zip_read", func() {
			fuzzMustBeResult(t, "Zip_read", Zip_read(l.maxEntries, int(l.maxEntryBytes), int(l.maxTotalBytes), int(l.maxRatio), data))
		})
		fuzzAnswer(t, "Zip_readEntry", func() {
			fuzzMustBeResult(t, "Zip_readEntry", Zip_readEntry(l.maxEntries, int(l.maxEntryBytes), int(l.maxTotalBytes), int(l.maxRatio), "a.txt", data))
		})
	})
}

// FuzzOffice: Std.Office.Xlsx.read / sheetNames and Std.Office.Docx.read,
// seeded with files the writers produce.
func FuzzOffice(f *testing.F) {
	sheet := map[string]any{
		"name": "S", "visibility": 0, "columnWidths": []any{}, "frozenRows": 0, "frozenColumns": 0,
		"merged": []any{}, "validations": []any{},
		"rows": []any{[]any{map[string]any{
			"kind": xlsxKindText, "text": "a", "number": 0.0, "flag": false, "parts": []any{},
			"bold": false, "italic": false, "size": 0, "fill": -1, "format": "", "wrap": false,
		}}},
	}
	if r, ok := fuzzTryResult(func() any { return Office_xlsxWrite([]any{sheet}) }); ok {
		f.Add(r)
	}
	if r, ok := fuzzTryResult(func() any {
		return Office_docxWrite([]any{docxBlockADT(docxBlock{kind: docxKindParagraph, runs: []docxRun{{text: "x"}}})})
	}); ok {
		f.Add(r)
	}
	f.Add(fuzzZipSeed([2]string{"[Content_Types].xml", "<Types/>"}, [2]string{"xl/workbook.xml", "<workbook><sheets><sheet name=\"a\" r:id=\"rId1\"/></sheets></workbook>"}))
	f.Add(fuzzZipSeed([2]string{"word/document.xml", "<w:document><w:body><w:p><w:r><w:t>x</w:t></w:r></w:p></w:body></w:document>"}))
	z := zipDefaultLimits
	f.Fuzz(func(t *testing.T, data string) {
		if len(data) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Office_xlsxRead", func() {
			fuzzMustBeResult(t, "Office_xlsxRead", Office_xlsxRead(z.maxEntries, int(z.maxEntryBytes), int(z.maxTotalBytes), int(z.maxRatio),
				16, 2000, 20000, 1024, data))
		})
		fuzzAnswer(t, "Office_xlsxSheetNames", func() { fuzzMustBeResult(t, "Office_xlsxSheetNames", Office_xlsxSheetNames(data)) })
		fuzzAnswer(t, "Office_docxRead", func() {
			fuzzMustBeResult(t, "Office_docxRead", Office_docxRead(z.maxEntries, int(z.maxEntryBytes), int(z.maxTotalBytes), int(z.maxRatio), 20000, 32, data))
		})
	})
}

// fuzzTryResult runs a writer for a seed and returns its Ok bytes.
func fuzzTryResult(run func() any) (string, bool) {
	defer func() { _ = recover() }()
	r, ok := run().(SkyResult[any, any])
	if !ok || r.Tag != 0 {
		return "", false
	}
	s, ok := r.OkValue.(string)
	return s, ok
}

// FuzzCompression: Std.Compression.gunzip and zstdDecompress (bounded).
func FuzzCompression(f *testing.F) {
	var gz bytes.Buffer
	w := gzip.NewWriter(&gz)
	_, _ = w.Write(bytes.Repeat([]byte("sky "), 64))
	_ = w.Close()
	f.Add(gz.String())
	if r, ok := fuzzTryResult(func() any { return anyTaskInvoke(Compression_zstdCompress("hello hello hello")) }); ok {
		f.Add(r)
	}
	f.Add("\x1f\x8b\x08\x00")
	f.Add("\x28\xb5\x2f\xfd")
	f.Fuzz(func(t *testing.T, data string) {
		if len(data) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Compression_gunzip", func() { _ = anyTaskInvoke(Compression_gunzip(data)) })
		fuzzAnswer(t, "Compression_gunzipWith", func() { _ = anyTaskInvoke(Compression_gunzipWith(1<<16, data)) })
		fuzzAnswer(t, "Compression_zstdDecompress", func() { _ = anyTaskInvoke(Compression_zstdDecompress(data)) })
	})
}

// fuzzImageGuard fails the target when imageGuard turns a panic into an Err:
// the Err keeps the request alive, but the panic is still a decoder bug.
func fuzzImageGuard(t *testing.T) func() {
	t.Helper()
	var hit string
	hook := func(op string, r any) { hit = fmt.Sprintf("%s: %v", op, r) }
	imageGuardRecovered.Store(&hook)
	return func() {
		imageGuardRecovered.Store(nil)
		if hit != "" {
			t.Fatalf("imageGuard recovered a panic in a decoder: %s", hit)
		}
	}
}

func fuzzImageSeeds(f *testing.F) {
	var p bytes.Buffer
	img := image.NewNRGBA(image.Rect(0, 0, 3, 2))
	img.Set(1, 1, color.NRGBA{R: 200, A: 128})
	_ = png.Encode(&p, img)
	f.Add(p.String())
	var g bytes.Buffer
	pal := image.NewPaletted(image.Rect(0, 0, 2, 2), []color.Color{color.Black, color.White})
	_ = gif.EncodeAll(&g, &gif.GIF{Image: []*image.Paletted{pal, pal}, Delay: []int{5, 5}})
	f.Add(g.String())
	f.Add("GIF89a\x01\x00\x01\x00\x00\x00\x00;")
	f.Add("\xff\xd8\xff\xe0\x00\x10JFIF\x00")
	f.Add("RIFF\x1a\x00\x00\x00WEBPVP8L\x0d\x00\x00\x00\x2f\x00\x00\x00\x10")
}

// FuzzImage: Std.Image decode paths (dimensions, frames, resize, crop, trim,
// toAlpha, thumbnail-sized resize to every output format).
func FuzzImage(f *testing.F) {
	fuzzImageSeeds(f)
	f.Fuzz(func(t *testing.T, data string) {
		if len(data) > fuzzMaxInput {
			return
		}
		done := fuzzImageGuard(t)
		defer done()
		fuzzAnswer(t, "Image", func() {
			_ = anyTaskInvoke(Image_dimensions(data))
			_ = anyTaskInvoke(Image_frames(data))
			for _, format := range []string{"preserve", "png", "jpeg", "gif", "webpLossless"} {
				_ = anyTaskInvoke(Image_resize(format, 80, 16, 16, data))
			}
			_ = anyTaskInvoke(Image_crop("png", 0, 0, 0, 2, 2, data))
			_ = anyTaskInvoke(Image_trim("png", 0, 10, 1, data))
			_ = anyTaskInvoke(Image_toAlpha(255, 255, 255, data))
		})
	})
}

// FuzzGif: the GIF block scanner and composer behind frames, reduceFrames and
// an animated resize.
func FuzzGif(f *testing.F) {
	fuzzImageSeeds(f)
	f.Fuzz(func(t *testing.T, data string) {
		if len(data) > fuzzMaxInput {
			return
		}
		done := fuzzImageGuard(t)
		defer done()
		fuzzAnswer(t, "gif", func() {
			_, _ = gifScan("fuzz", []byte(data), gifScanLimits{})
			_ = anyTaskInvoke(Image_reduceFrames(2, data))
			_ = anyTaskInvoke(Image_resize("gif", 0, 8, 8, data))
		})
	})
}

// fuzzColour is opaque black in the canvas kernels' packed RGBA form.
var fuzzColour = 255

// FuzzFont: a TTF / OTF from bytes (Std.Image.Canvas.fontFromBytes), then a
// measure and a draw with it.
func FuzzFont(f *testing.F) {
	f.Add(string(goregular.TTF), 0)
	f.Add(string(goregular.TTF[:256]), 0)
	f.Add("OTTO\x00\x01\x00\x00", 0)
	f.Add("ttcf\x00\x01\x00\x00\x00\x00\x00\x02", 1)
	f.Add("\x00\x01\x00\x00\x00\x0a", 0)
	f.Fuzz(func(t *testing.T, data string, index int) {
		// A real font is larger than the other targets' bound.
		if len(data) > 4*fuzzMaxInput {
			return
		}
		done := fuzzImageGuard(t)
		defer done()
		fuzzAnswer(t, "Image_canvasFontFromBytes", func() {
			r := Image_canvasFontFromBytes(data, index)
			if fuzzMustBeResult(t, "Image_canvasFontFromBytes", r) != 0 {
				return
			}
			font := r.(SkyResult[any, any]).OkValue
			_ = Image_canvasMeasure(font, 12.0, "Sky é中")
			c := Image_canvasText(font, 12.0, fuzzColour, 0, 0, "Sky", Image_canvasBlank(16, 16, fuzzColour))
			_ = anyTaskInvoke(Image_canvasEncode("png", 0, c))
		})
	})
}
