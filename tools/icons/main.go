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
	"os"
	"strconv"

	"rust-box/internal/logo"
)

func draw(size int, l logo.Look) *image.NRGBA {
	return logo.Draw(size, 8, func(x, y float64) color.NRGBA { return logo.Tile(x, y, l) })
}

// ico builds an .ico file with uncompressed 32-bit images.
func ico(sizes []int, l logo.Look) []byte {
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
	rust, white, grey := logo.Rust, logo.Rust.Left, logo.Rust.Right
	for name, c := range map[string]logo.Look{
		"ok":    rust,
		"busy":  {Cloud: logo.RGB(0x62a0f5), Left: white, Right: grey},
		"off":   {Cloud: logo.RGB(0x7a7a7a), Left: logo.RGB(0xb0b0b0), Right: logo.RGB(0x8c8c8c)},
		"error": {Cloud: white, Left: logo.RGB(0xf04438), Right: logo.RGB(0xb42318)},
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
