// Command server stores the files without an interface, for a machine with no
// screen. People use cmd/rust-box.
package main

import (
	"context"
	"flag"
	"fmt"
	"log/slog"
	"net"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"

	"rust-box/internal/host"
	"rust-box/internal/link"
)

func main() {
	addr := flag.String("addr", fmt.Sprintf("127.0.0.1:%d", host.DefaultPort), "address to listen on")
	data := flag.String("data", "data", "data folder")
	keep := flag.Int("keep", 0, "days to keep deleted files and earlier versions (0 = forever)")
	invites := flag.Int("codes", 0, "how many link codes to show at startup")
	public := flag.String("public", "", "public address (name:port) to add to the codes")
	flag.Parse()
	log := slog.New(slog.NewTextHandler(os.Stderr, nil))
	if err := run(*addr, *data, *public, *keep, *invites, log); err != nil {
		log.Error("the server stopped", "err", err)
		os.Exit(1)
	}
}

func run(addr, data, public string, keep, invites int, log *slog.Logger) error {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	h, err := host.Open(ctx, data, log)
	if err != nil {
		return err
	}
	defer h.Close()
	if err := h.Listen(addr); err != nil {
		return err
	}
	for range invites {
		ips, extra := addresses(addr), []string{}
		if public != "" {
			extra = append(extra, public)
		}
		code, err := h.Invite(ctx, ips, extra...)
		if err != nil {
			return err
		}
		fmt.Println(code)
	}
	for {
		if _, err := h.Clean(ctx, keep); err != nil && ctx.Err() == nil {
			log.Error("the cleanup failed", "err", err)
		}
		select {
		case <-ctx.Done():
			return nil
		case <-time.After(12 * time.Hour):
		}
	}
}

// addresses returns the addresses that go in the codes.
func addresses(addr string) (out []string) {
	ip, _, _ := net.SplitHostPort(addr)
	if ip != "" && ip != "0.0.0.0" && ip != "::" {
		return []string{strings.Trim(ip, "[]")}
	}
	for _, a := range link.LocalIPs() {
		out = append(out, a.String())
	}
	return out[:min(len(out), 6)]
}
