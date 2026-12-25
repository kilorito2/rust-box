// Package logo draws the program's logo: an open box with a cloud peeking out.
package logo

import (
	"image"
	"image/color"
	"math"
)

// Look holds the colors of the drawing.
type Look struct{ Cloud, Left, Right color.NRGBA }

// RGB builds an opaque color from 0xRRGGBB.
func RGB(v uint32) color.NRGBA { return color.NRGBA{uint8(v >> 16), uint8(v >> 8), uint8(v), 255} }

// Rust is the usual look.
var Rust = Look{RGB(0xf0803c), RGB(0xf4f4f4), RGB(0xbdbdbd)}

func circle(x, y, cx, cy, r float64) bool { return math.Hypot(x-cx, y-cy) <= r }

// Box returns the color on a 64 × 64 canvas, transparent outside the drawing. The
// cloud goes sunk units down into the box: from 32 on it can't be seen. It's the
// same drawing as internal/app/web/icon.svg.
func Box(x, y float64, c Look, sunk float64) color.NRGBA {
	d := math.Abs(x - 32)      // distance to the middle edge
	rim := 40.5 - (d-1)*9.5/20 // rim of the box, lower in the center
	if d > 1 && d < 21 && y > rim && y < rim+16.5 {
		if x < 32 {
			return c.Left
		}
		return c.Right
	}
	if u := y - sunk; y < rim-2.5 && (circle(x, u, 21.5, 26, 8.5) || circle(x, u, 32.5, 19.5, 11.5) || circle(x, u, 43.5, 26.5, 7.5) || (x > 21.5 && x < 43.5 && u > 24)) {
		return c.Cloud
	}
	return color.NRGBA{}
}

// Tile is the box on its dark, rounded background, as in the program's icon.
func Tile(x, y float64, c Look) color.NRGBA {
	dx, dy := math.Max(15-x, x-49), math.Max(15-y, y-49)
	if dx > 0 && dy > 0 && math.Hypot(dx, dy) > 15 {
		return color.NRGBA{}
	}
	if b := Box(x, y, c, 0); b.A > 0 {
		return b
	}
	k := y / 64 // background: from #2b2b2b to #121212
	v := uint8(0x2b - k*(0x2b-0x12))
	return color.NRGBA{v, v, v, 255}
}

// Draw paints a size × size image, taking samples × samples points in each pixel to
// smooth the edges.
func Draw(size, samples int, at func(x, y float64) color.NRGBA) *image.NRGBA {
	img := image.NewNRGBA(image.Rect(0, 0, size, size))
	scale := 64 / float64(size*samples)
	for py := range size {
		for px := range size {
			var r, g, b, a float64
			for sy := range samples {
				for sx := range samples {
					c := at((float64(px*samples+sx)+.5)*scale, (float64(py*samples+sy)+.5)*scale)
					w := float64(c.A)
					r, g, b, a = r+float64(c.R)*w, g+float64(c.G)*w, b+float64(c.B)*w, a+w
				}
			}
			if a > 0 {
				img.SetNRGBA(px, py, color.NRGBA{uint8(r/a + .5), uint8(g/a + .5), uint8(b/a + .5), uint8(a/float64(samples*samples) + .5)})
			}
		}
	}
	return img
}
