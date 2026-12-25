package link

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"net"
	"net/netip"
	"strings"
	"time"
)

// The router may give the server a different address. To find it anyway, the
// client asks the whole local network over UDP "who has this fingerprint?". The
// answer isn't trusted: it only provides an address, and TLS checks who is there.
const (
	askPrefix    = "rust-box? "
	answerPrefix = "rust-box! "
	discoverWait = 1500 * time.Millisecond
)

func tag(fp [sha256.Size]byte) string { return hex.EncodeToString(fp[:16]) }

// Discover asks targets and returns the addresses that answered.
func Discover(ctx context.Context, fp [sha256.Size]byte, targets []netip.AddrPort) []string {
	var from *net.UDPAddr
	if len(targets) == 1 && targets[0].Addr().IsLoopback() {
		from = &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)}
	}
	conn, err := net.ListenUDP("udp4", from)
	if err != nil {
		return nil
	}
	defer conn.Close()
	for _, t := range targets {
		_, _ = conn.WriteToUDPAddrPort([]byte(askPrefix+tag(fp)), t) // if one network fails, the others remain
	}
	end := time.Now().Add(discoverWait)
	if d, ok := ctx.Deadline(); ok && d.Before(end) {
		end = d
	}
	_ = conn.SetReadDeadline(end)
	var out []string
	seen := map[string]bool{}
	buf := make([]byte, 256)
	for len(out) < 8 {
		n, from, err := conn.ReadFromUDPAddrPort(buf)
		if err != nil {
			var ne net.Error
			if errors.As(err, &ne) && !ne.Timeout() {
				continue // Windows reports ICMP errors from closed destinations here
			}
			break
		}
		port, ok := strings.CutPrefix(string(buf[:n]), answerPrefix+tag(fp)+" ")
		h := net.JoinHostPort(from.Addr().Unmap().String(), port)
		if ok && !seen[h] && validHost(h) {
			seen[h] = true
			out = append(out, h)
			if len(targets) == 1 {
				break
			}
		}
	}
	return out
}

func validHost(h string) bool {
	_, err := netip.ParseAddrPort(h)
	return err == nil
}

// Answer replies to Discover's questions until conn is closed.
func Answer(conn *net.UDPConn, fp [sha256.Size]byte, port string) {
	buf := make([]byte, 256)
	for {
		n, from, err := conn.ReadFromUDPAddrPort(buf)
		if errors.Is(err, net.ErrClosed) {
			return
		}
		if err != nil {
			time.Sleep(100 * time.Millisecond)
			continue
		}
		if string(buf[:n]) == askPrefix+tag(fp) {
			_, _ = conn.WriteToUDPAddrPort([]byte(answerPrefix+tag(fp)+" "+port), from)
		}
	}
}

// LocalIPs returns this device's IPv4 addresses on private networks or VPNs,
// starting with the one used to reach the outside.
func LocalIPs() (out []netip.Addr) {
	for _, p := range localPrefixes() {
		out = append(out, p.Addr())
	}
	// Connecting a UDP socket sends nothing: it only asks the system for the route.
	if c, err := net.Dial("udp4", "192.0.2.1:9"); err == nil {
		main := c.LocalAddr().(*net.UDPAddr).AddrPort().Addr().Unmap()
		_ = c.Close()
		for i, a := range out {
			if a == main {
				out[0], out[i] = out[i], out[0]
			}
		}
	}
	return out
}

func localPrefixes() (out []netip.Prefix) {
	ifaces, err := net.Interfaces()
	if err != nil {
		return nil
	}
	for _, i := range ifaces {
		if i.Flags&net.FlagUp == 0 || i.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, err := i.Addrs()
		if err != nil {
			continue
		}
		for _, a := range addrs {
			p, err := netip.ParsePrefix(a.String())
			if err == nil && p.Addr().Is4() && !p.Addr().IsLinkLocalUnicast() {
				out = append(out, p)
			}
		}
	}
	return out
}

func broadcastTargets(port string) (out []netip.AddrPort) {
	for _, p := range localPrefixes() {
		if p.Bits() > 30 {
			continue // point-to-point VPN: there is no broadcast
		}
		ip := p.Addr().As4()
		for i := p.Bits(); i < 32; i++ {
			ip[i/8] |= 1 << (7 - i%8)
		}
		if t, err := netip.ParseAddrPort(net.JoinHostPort(netip.AddrFrom4(ip).String(), port)); err == nil {
			out = append(out, t)
		}
	}
	return out
}
