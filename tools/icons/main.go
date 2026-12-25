// Command icons draws the program's icons. Run it by hand when the design
// changes: go run ./tools/icons
package main

import (
	"bytes"
	"encoding/binary"
	"image"
	"image/color"
	"image/png"
	"log"
	"math"
	"os"
	"strconv"
)

type look struct{ cloud, left, right color.NRGBA }

func rgb(v uint32) color.NRGBA { return color.NRGBA{uint8(v >> 16), uint8(v >> 8), uint8(v), 255} }

func circle(x, y, cx, cy, r float64) bool { return math.Hypot(x-cx, y-cy) <= r }

// at returns the color on a 64 × 64 canvas. It's the same drawing as
// internal/app/web/icon.svg: an open box with a cloud peeking out.
func at(x, y float64, c look) color.NRGBA {
	dx, dy := math.Max(15-x, x-49), math.Max(15-y, y-49)
	if dx > 0 && dy > 0 && math.Hypot(dx, dy) > 15 {
		return color.NRGBA{}
	}
	d := math.Abs(x - 32)      // distance to the middle edge
	rim := 40.5 - (d-1)*9.5/20 // rim of the box, lower in the center
	if d > 1 && d < 21 && y > rim && y < rim+16.5 {
		if x < 32 {
			return c.left
		}
		return c.right
	}
	if y < rim-2.5 && (circle(x, y, 21.5, 26, 8.5) || circle(x, y, 32.5, 19.5, 11.5) || circle(x, y, 43.5, 26.5, 7.5) || (x > 21.5 && x < 43.5 && y > 24)) {
		return c.cloud
	}
	k := y / 64 // background: from #2b2b2b to #121212
	v := uint8(0x2b - k*(0x2b-0x12))
	return color.NRGBA{v, v, v, 255}
}

func draw(size int, l look) *image.NRGBA {
	const ss = 8 // samples per side, to smooth the edges
	img := image.NewNRGBA(image.Rect(0, 0, size, size))
	scale := 64 / float64(size*ss)
	for py := range size {
		for px := range size {
			var r, g, b, a float64
			for sy := range ss {
				for sx := range ss {
					c := at((float64(px*ss+sx)+.5)*scale, (float64(py*ss+sy)+.5)*scale, l)
					w := float64(c.A)
					r, g, b, a = r+float64(c.R)*w, g+float64(c.G)*w, b+float64(c.B)*w, a+w
				}
			}
			if a > 0 {
				img.SetNRGBA(px, py, color.NRGBA{uint8(r/a + .5), uint8(g/a + .5), uint8(b/a + .5), uint8(a/(ss*ss) + .5)})
			}
		}
	}
	return img
}

// ico builds an .ico file with uncompressed 32-bit images.
func ico(sizes []int, l look) []byte {
	var dir, data bytes.Buffer
	w := func(b *bytes.Buffer, v ...any) {
		for _, x := range v {
			if err := binary.Write(b, binary.LittleEndian, x); err != nil {
				log.Fatal(err)
			}
		}
	}
	w(&dir, uint16(0), uint16(1), uint16(len(sizes)))
	for _, n := range sizes {
		img := draw(n, l)
		mask := (n + 31) / 32 * 4 * n
		length := 40 + n*n*4 + mask
		w(&dir, uint8(n), uint8(n), uint8(0), uint8(0), uint16(1), uint16(32), uint32(length), uint32(6+16*len(sizes)+data.Len()))
		w(&data, uint32(40), int32(n), int32(2*n), uint16(1), uint16(32), uint32(0), uint32(n*n*4), int32(0), int32(0), uint32(0), uint32(0))
		for y := n - 1; y >= 0; y-- {
			for x := range n {
				c := img.NRGBAAt(x, y)
				data.Write([]byte{c.B, c.G, c.R, c.A})
			}
		}
		data.Write(make([]byte, mask))
	}
	return append(dir.Bytes(), data.Bytes()...)
}

func main() {
	save := func(name string, b []byte) {
		if err := os.WriteFile(name, b, 0o644); err != nil {
			log.Fatal(err)
		}
	}
	white, grey := rgb(0xf4f4f4), rgb(0xbdbdbd)
	rust := look{rgb(0xf0803c), white, grey}
	for name, c := range map[string]look{
		"ok":    rust,
		"busy":  {rgb(0x62a0f5), white, grey},
		"off":   {rgb(0x7a7a7a), rgb(0xb0b0b0), rgb(0x8c8c8c)},
		"error": {white, rgb(0xf04438), rgb(0xb42318)},
	} {
		save("internal/desktop/icons/"+name+".ico", ico([]int{16, 20, 24, 32, 48}, c))
	}
	for _, n := range []int{16, 32, 48, 256} {
		var b bytes.Buffer
		if err := png.Encode(&b, draw(n, rust)); err != nil {
			log.Fatal(err)
		}
		save("cmd/rust-box/winres/icon"+strconv.Itoa(n)+".png", b.Bytes())
	}
}
