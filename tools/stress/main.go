// Command stress puts the real program to the test: many files, random changes on
// both devices and sudden kills. It only works inside ./sandbox.
//
//	go run ./tools/stress -exe bin/rust-box.exe -files 20000 -seconds 40
package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io/fs"
	"log"
	"math/rand/v2"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

type machine struct {
	exe, home, dir, panel string
	key                   string
	cmd                   *exec.Cmd
}

func (m *machine) start() error {
	file := filepath.Join(m.home, "panel.json")
	_ = os.Remove(file)
	m.cmd = exec.Command(m.exe, "-home", m.home, "-panel", m.panel, "-lan", "127.0.0.1", "-background", "-no-tray")
	if err := m.cmd.Start(); err != nil {
		return err
	}
	for range 300 {
		var in struct{ Addr, Key string }
		if b, err := os.ReadFile(file); err == nil && json.Unmarshal(b, &in) == nil {
			m.key = in.Key
			if m.call("state", nil, nil) == nil {
				return nil
			}
		}
		time.Sleep(50 * time.Millisecond)
	}
	return errors.New("didn't start: look at " + m.home + "/logs")
}

func (m *machine) kill() { _ = m.cmd.Process.Kill(); _ = m.cmd.Wait() }

func (m *machine) call(route string, body, out any) error {
	method, b := http.MethodGet, []byte(nil)
	if body != nil {
		method = http.MethodPost
		b, _ = json.Marshal(body)
	}
	req, err := http.NewRequest(method, "http://"+m.panel+"/api/"+route, bytes.NewReader(b))
	if err != nil {
		return err
	}
	req.Header.Set("X-Rustbox-Panel", m.key)
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		return err
	}
	defer res.Body.Close()
	if res.StatusCode != http.StatusOK {
		var e struct{ Error string }
		_ = json.NewDecoder(res.Body).Decode(&e)
		return errors.New(e.Error)
	}
	if out == nil {
		return nil
	}
	return json.NewDecoder(res.Body).Decode(out)
}

// tree returns each file's hash; folders get a zero hash.
func tree(dir string) (map[string][32]byte, error) {
	out := map[string][32]byte{}
	err := filepath.WalkDir(dir, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.IsDir() && d.Name() == ".rustbox" {
			return filepath.SkipDir
		}
		rel, _ := filepath.Rel(dir, p)
		if d.IsDir() {
			out[rel] = [32]byte{}
			return nil
		}
		b, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		out[rel] = sha256.Sum256(b)
		return nil
	})
	return out, err
}

func diff(a, b *machine) string {
	x, err1 := tree(a.dir)
	y, err2 := tree(b.dir)
	if err := errors.Join(err1, err2); err != nil {
		return err.Error()
	}
	for p, h := range x {
		if g, ok := y[p]; !ok || g != h {
			return "differs between the two devices: " + p
		}
	}
	for p := range y {
		if _, ok := x[p]; !ok {
			return "extra on the second one: " + p
		}
	}
	return ""
}

// settle waits for both to finish and match.
func settle(a, b *machine, limit time.Duration) error {
	var last string
	for end := time.Now().Add(limit); time.Now().Before(end); time.Sleep(300 * time.Millisecond) {
		calm := true
		for _, m := range []*machine{a, b} {
			var st struct {
				Sync struct {
					Phase    string
					Problems []struct{ Path, Reason string }
				}
			}
			if err := m.call("state", nil, &st); err != nil || st.Sync.Phase != "ok" || len(st.Sync.Problems) > 0 {
				calm, last = false, fmt.Sprintf("%s: %+v %v", m.home, st.Sync, err)
			}
		}
		if !calm {
			continue
		}
		if last = diff(a, b); last == "" {
			return nil
		}
	}
	return errors.New("they didn't end up the same: " + last)
}

func write(p, text string) {
	_ = os.MkdirAll(filepath.Dir(p), 0o755)
	_ = os.WriteFile(p, []byte(text), 0o644) // may clash with the program: that's part of the test
}

func main() {
	exe := flag.String("exe", "bin/rust-box.exe", "program to test")
	count := flag.Int("files", 20000, "initial files")
	secs := flag.Int("seconds", 40, "how long the random changes with kills last")
	port := flag.Int("port", 8290, "first panel port")
	seed := flag.Uint64("seed", uint64(time.Now().UnixNano()), "random seed")
	keep := flag.Bool("keep", false, "don't delete the test folder")
	flag.Parse()
	if err := run(*exe, *count, *secs, *port, *seed, *keep); err != nil {
		log.Fatal("FAILED: ", err)
	}
	fmt.Println("All good.")
}

func run(exe string, count, secs, port int, seed uint64, keep bool) error {
	box, err := filepath.Abs(filepath.Join("sandbox", "stress", fmt.Sprintf("%d-%d", time.Now().UnixNano(), port)))
	if err != nil {
		return err
	}
	if exe, err = filepath.Abs(exe); err != nil {
		return err
	}
	fmt.Println("folder:", box, "seed:", seed)
	rnd := rand.New(rand.NewPCG(seed, 1))
	pc := func(i int) *machine {
		return &machine{exe: exe, home: filepath.Join(box, fmt.Sprint("config", i)), dir: filepath.Join(box, fmt.Sprint("Device ", i)), panel: fmt.Sprint("127.0.0.1:", port+i)}
	}
	a, b := pc(1), pc(2)
	for i := range count {
		write(filepath.Join(a.dir, fmt.Sprintf("group %d", i%40), fmt.Sprintf("sub %d", i%400), fmt.Sprintf("file %d.txt", i)), strings.Repeat(fmt.Sprintln("content", i), rnd.IntN(200)))
	}
	timer := time.Now()
	lap := func(what string) {
		fmt.Printf("%-44s %6.1f s\n", what, time.Since(timer).Seconds())
		timer = time.Now()
	}
	if err := errors.Join(a.start(), b.start()); err != nil {
		return err
	}
	defer func() { a.kill(); b.kill() }()
	if err := a.call("setup", map[string]any{"role": "host", "dir": a.dir, "name": "one"}, nil); err != nil {
		return err
	}
	if err := a.call("settings", map[string]any{"lan": true}, nil); err != nil {
		return err
	}
	var inv struct{ Code string }
	for i := 0; ; i++ {
		if err = a.call("invite", map[string]any{}, &inv); err == nil {
			break
		} else if i > 50 {
			return err
		}
		time.Sleep(100 * time.Millisecond)
	}
	if err := b.call("setup", map[string]any{"role": "member", "dir": b.dir, "name": "two", "code": inv.Code}, nil); err != nil {
		return err
	}
	if err := settle(a, b, 10*time.Minute); err != nil {
		return err
	}
	lap(fmt.Sprintf("copy %d files from one device to the other", count))
	b.kill()
	if err := b.start(); err != nil {
		return err
	}
	if err := settle(a, b, time.Minute); err != nil {
		return err
	}
	lap("reopen and check everything")

	canary := map[string]string{}
	kills, ops := 0, 0
	nextKill := time.Now().Add(3 * time.Second)
	for end := time.Now().Add(time.Duration(secs) * time.Second); time.Now().Before(end); ops++ {
		m := []*machine{a, b}[rnd.IntN(2)]
		p := filepath.Join(m.dir, fmt.Sprintf("random %d", rnd.IntN(5)), fmt.Sprintf("f%d.txt", rnd.IntN(30)))
		switch rnd.IntN(8) {
		case 0, 1, 2, 3:
			write(p, strings.Repeat(fmt.Sprintln(ops, rnd.Uint64()), rnd.IntN(3000)))
		case 4:
			_ = os.Remove(p)
		case 5:
			_ = os.Rename(p, filepath.Join(m.dir, fmt.Sprintf("random %d", rnd.IntN(5)), fmt.Sprintf("moved %d.txt", rnd.IntN(30))))
		case 6:
			_ = os.Rename(filepath.Dir(p), filepath.Join(m.dir, fmt.Sprintf("folder %d", rnd.IntN(4))))
		case 7: // nobody else touches it: it has to survive intact
			rel, text := filepath.Join("untouchable", fmt.Sprint(ops, ".txt")), fmt.Sprint("unique ", ops)
			write(filepath.Join(m.dir, rel), text)
			canary[rel] = text
		}
		if time.Now().After(nextKill) {
			m.kill()
			kills++
			time.Sleep(time.Duration(rnd.IntN(800)) * time.Millisecond)
			if err := m.start(); err != nil {
				return err
			}
			nextKill = time.Now().Add(time.Duration(1500+rnd.IntN(3000)) * time.Millisecond)
		}
		time.Sleep(time.Duration(rnd.IntN(60)) * time.Millisecond)
	}
	lap(fmt.Sprintf("%d random changes with %d kills", ops, kills))
	if err := settle(a, b, 3*time.Minute); err != nil {
		return err
	}
	lap("match again")
	for rel, text := range canary {
		if got, err := os.ReadFile(filepath.Join(b.dir, rel)); err != nil || string(got) != text {
			return fmt.Errorf("lost or changed %s: %v", rel, err)
		}
	}
	fmt.Printf("%d untouchable files, all intact\n", len(canary))
	a.kill()
	b.kill()
	if keep {
		return nil
	}
	return os.RemoveAll(box) // if it failed, it stays for inspection
}
