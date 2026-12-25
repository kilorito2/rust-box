package desktop

import (
	_ "embed"
	"time"

	"fyne.io/systray"
)

//go:embed icons/ok.ico
var iconOK []byte

//go:embed icons/busy.ico
var iconBusy []byte

//go:embed icons/off.ico
var iconOff []byte

//go:embed icons/error.ico
var iconError []byte

// Mood is the color of the icon.
type Mood int

// Icon states.
const (
	MoodOK Mood = iota
	MoodBusy
	MoodOff
	MoodError
)

// Tray holds the actions of the tray icon.
type Tray struct {
	Look       func() (mood Mood, text string, paused bool) // what to show now
	OpenPanel  func()
	OpenFolder func()
	Pause      func(on bool)
	Quit       func()
	Done       <-chan struct{} // closed when the program ends
}

// Run shows the icon until Done is closed. It has to run on the main thread.
func (t Tray) Run() {
	systray.Run(func() {
		systray.SetOnTapped(t.OpenPanel)
		panel := systray.AddMenuItem("Open Rust Box", "")
		folder := systray.AddMenuItem("Open the folder", "")
		systray.AddSeparator()
		status := systray.AddMenuItem("", "")
		status.Disable()
		pause := systray.AddMenuItem("Pause", "")
		systray.AddSeparator()
		quit := systray.AddMenuItem("Close", "")

		paused, mood, text := false, Mood(-1), ""
		look := func() {
			m, s, p := t.Look()
			if m != mood {
				mood = m
				systray.SetIcon(map[Mood][]byte{MoodOK: iconOK, MoodBusy: iconBusy, MoodOff: iconOff, MoodError: iconError}[m])
			}
			if s != text {
				text = s
				systray.SetTooltip("Rust Box: " + s)
				status.SetTitle(s)
			}
			if p != paused {
				paused = p
				pause.SetTitle(map[bool]string{true: "Resume", false: "Pause"}[p])
			}
		}
		look()
		go func() {
			tick := time.NewTicker(time.Second)
			defer tick.Stop()
			for {
				select {
				case <-panel.ClickedCh:
					t.OpenPanel()
				case <-folder.ClickedCh:
					t.OpenFolder()
				case <-pause.ClickedCh:
					t.Pause(!paused)
				case <-quit.ClickedCh:
					t.Quit()
				case <-t.Done:
					systray.Quit()
					return
				case <-tick.C:
				}
				look()
			}
		}()
	}, nil)
}
