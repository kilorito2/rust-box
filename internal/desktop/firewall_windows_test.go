package desktop

import "testing"

func TestRuleBlocks(t *testing.T) {
	const exe = `C:\Users\Ana\AppData\Local\Programs\RustBox\RustBox.exe`
	const app = `|App=C:\users\ana\appdata\local\programs\rustbox\rustbox.exe|Name=rustbox.exe|`
	for rule, want := range map[string]bool{
		"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Public" + app:                 true,
		"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private|Profile=Public" + app: true,
		"v2.33|Action=Block|Active=TRUE|Dir=In" + app:                                           true,
		"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|Profile=Public" + app:                false,
		"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private" + app:                false,
		"v2.33|Action=Block|Active=FALSE|Dir=In|Protocol=6|Profile=Public" + app:                false,
		"v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=6|Profile=Public" + app:                 false,
		"v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=6|Profile=Public" + app:                false,
		"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Public|App=C:\\other.exe|":    false,
		"v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Public|Name=no program|":      false,
		"": false,
	} {
		if got := ruleBlocks(rule, exe, 4); got != want {
			t.Errorf("%q: %v", rule, got)
		}
	}
}

func TestFirewallBlocks(t *testing.T) {
	if blocked, err := FirewallBlocks(`C:\missing\none.exe`); err != nil || blocked {
		t.Fatal(blocked, err)
	}
}
