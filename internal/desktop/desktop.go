// Package desktop gathers what depends on the operating system: opening folders,
// dialogs, automatic start, installation and the tray icon.
package desktop

// Answer is the reply to a question.
type Answer int

// Possible answers.
const (
	Cancel Answer = iota
	Yes
	No
)
