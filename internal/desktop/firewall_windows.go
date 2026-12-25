package desktop

import (
	"errors"
	"fmt"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

// If the person chooses "Cancel" when Windows asks about the network, a rule that
// blocks the program is left behind and Windows never asks again. This detects and
// fixes that.

const firewallRules = `SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules`

// AllowFlag is the parameter the program uses to call itself, now with
// administrator rights, to change the rules.
const AllowFlag = "allow-network"

var (
	clsidFirewall = windows.GUID{Data1: 0xE2B3C97F, Data2: 0x6AE1, Data3: 0x41AC, Data4: [8]byte{0x81, 0x7A, 0xF6, 0xF9, 0x21, 0x66, 0xD7, 0xDD}}
	iidFirewall   = windows.GUID{Data1: 0x98325047, Data2: 0xC671, Data3: 0x4174, Data4: [8]byte{0x8D, 0x81, 0xDE, 0xFC, 0xD3, 0xF0, 0x31, 0x86}}
)

var profileNames = map[string]int32{"Domain": 1, "Private": 2, "Public": 4}

// FirewallBlocks tells whether Windows Firewall is blocking connections that reach
// exe over the networks in use.
func FirewallBlocks(exe string) (bool, error) {
	active, err := guardedProfiles()
	if err != nil || active == 0 {
		return false, err
	}
	k, err := registry.OpenKey(registry.LOCAL_MACHINE, firewallRules, registry.QUERY_VALUE)
	if err != nil {
		return false, err
	}
	defer k.Close()
	names, err := k.ReadValueNames(-1)
	if err != nil {
		return false, err
	}
	for _, n := range names {
		if rule, _, err := k.GetStringValue(n); err == nil && ruleBlocks(rule, exe, active) {
			return true, nil
		}
	}
	return false, nil
}

// ruleBlocks interprets a rule: "v2.33|Action=Block|Active=TRUE|Dir=In|…".
func ruleBlocks(rule, exe string, active int32) bool {
	var profiles int32
	var app string
	matches := 0
	for _, part := range strings.Split(rule, "|") {
		k, v, _ := strings.Cut(part, "=")
		switch k {
		case "Action":
			if v != "Block" {
				return false
			}
			matches++
		case "Active":
			if v != "TRUE" {
				return false
			}
			matches++
		case "Dir":
			if v != "In" {
				return false
			}
			matches++
		case "Protocol":
			if v != "6" { // TCP
				return false
			}
		case "Profile":
			profiles |= profileNames[v]
		case "App":
			app = v
		}
	}
	if full, err := registry.ExpandString(app); err == nil {
		app = full
	}
	return matches == 3 && strings.EqualFold(app, exe) && (profiles == 0 || profiles&active != 0)
}

// guardedProfiles returns the network types in use that have the firewall on.
func guardedProfiles() (active int32, err error) {
	err = withCOM(func() error {
		p, err := create(&clsidFirewall, &iidFirewall)
		if err != nil {
			return err
		}
		defer p.release()
		var current int32
		if err := p.call(7, uintptr(unsafe.Pointer(&current))); err != nil { // get_CurrentProfileTypes
			return err
		}
		for _, bit := range profileNames {
			var on int16
			if current&bit == 0 {
				continue
			}
			if err := p.call(8, uintptr(bit), uintptr(unsafe.Pointer(&on))); err != nil { // get_FirewallEnabled
				return err
			}
			if on != 0 {
				active |= bit
			}
		}
		return nil
	})
	return active, err
}

// AskFirewall opens exe as administrator so it can allow its connections. Windows
// shows its own permission prompt.
func AskFirewall(exe string) error {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	owner := frontWindow()
	defer func() { _, _, _ = procDestroyWindow.Call(owner) }()
	verb, file, args := windows.StringToUTF16Ptr("runas"), windows.StringToUTF16Ptr(exe), windows.StringToUTF16Ptr("-"+AllowFlag)
	err := windows.ShellExecute(windows.Handle(owner), verb, file, args, nil, windows.SW_HIDE)
	if errors.Is(err, windows.ERROR_CANCELLED) {
		return errors.New("administrator permission wasn't given: Windows is still blocking the connections")
	}
	return err
}

// AllowFirewall replaces exe's inbound rules with one that allows it, the same as
// choosing "Allow" when Windows asks. It needs to be administrator.
func AllowFirewall(exe string) error {
	dir, err := windows.GetSystemDirectory()
	if err != nil {
		return err
	}
	netsh := func(args ...string) error {
		cmd := exec.Command(filepath.Join(dir, "netsh.exe"), append([]string{"advfirewall", "firewall"}, args...)...)
		cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true, CreationFlags: windows.CREATE_NO_WINDOW}
		return cmd.Run()
	}
	_ = netsh("delete", "rule", "name=all", "dir=in", "program="+exe) // fails if there were none
	if err := netsh("add", "rule", "name="+displayName, "dir=in", "action=allow", "program="+exe, "enable=yes", "profile=private,public"); err != nil {
		return fmt.Errorf("change Windows Firewall: %w", err)
	}
	return nil
}
