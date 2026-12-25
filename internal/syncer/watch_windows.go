package syncer

import (
	"io/fs"
	"path/filepath"
	"sync/atomic"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// watcher reports changes at any level of the folder. fsnotify opens each
// subfolder separately, and on Windows that prevents renaming the ones that
// contain them; a single recursive watch on the root bothers nobody.
type watcher struct {
	events chan string // relative path; "" if notifications were lost
	dir    windows.Handle
	event  windows.Handle
	done   chan struct{}
	closed atomic.Bool
}

const watchMask = windows.FILE_NOTIFY_CHANGE_FILE_NAME | windows.FILE_NOTIFY_CHANGE_DIR_NAME |
	windows.FILE_NOTIFY_CHANGE_SIZE | windows.FILE_NOTIFY_CHANGE_LAST_WRITE

func newWatcher(dir string) (*watcher, error) {
	p, err := windows.UTF16PtrFromString(dir)
	if err != nil {
		return nil, err
	}
	h, err := windows.CreateFile(p, windows.FILE_LIST_DIRECTORY, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE,
		nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OVERLAPPED, 0)
	if err != nil {
		return nil, err
	}
	ev, err := windows.CreateEvent(nil, 1, 0, nil)
	if err != nil {
		_ = windows.CloseHandle(h)
		return nil, err
	}
	w := &watcher{events: make(chan string, 256), dir: h, event: ev, done: make(chan struct{})}
	go w.loop()
	return w, nil
}

func (w *watcher) loop() {
	defer close(w.done)
	buf := make([]uint32, 16<<10) // 64 KB aligned, the maximum for network folders
	size := uint32(len(buf) * 4)
	base := unsafe.Pointer(&buf[0])
	for !w.closed.Load() {
		ov := &windows.Overlapped{HEvent: w.event}
		if windows.ReadDirectoryChanges(w.dir, (*byte)(base), size, true, watchMask, nil, ov, 0) != nil {
			return
		}
		var n uint32
		if windows.GetOverlappedResult(w.dir, ov, &n, true) != nil {
			return // Close canceled the read, or the folder vanished
		}
		if n == 0 { // there were more changes than fit
			w.send("")
			continue
		}
		for off := uint32(0); off < n; {
			info := (*windows.FileNotifyInformation)(unsafe.Add(base, off))
			w.send(filepath.ToSlash(windows.UTF16ToString(unsafe.Slice(&info.FileName, info.FileNameLength/2))))
			if info.NextEntryOffset == 0 {
				break
			}
			off += info.NextEntryOffset
		}
	}
}

// send doesn't block: with the queue full there's already a pending cycle that will see it.
func (w *watcher) send(p string) {
	select {
	case w.events <- p:
	default:
	}
}

func (w *watcher) refresh(fs.FS) {}

func (w *watcher) close() {
	w.closed.Store(true)
	for stopped := false; !stopped; {
		_ = windows.CancelIoEx(w.dir, nil) // repeated: it might be between two reads
		select {
		case <-w.done:
			stopped = true
		case <-time.After(10 * time.Millisecond):
		}
	}
	_ = windows.CloseHandle(w.dir)
	_ = windows.CloseHandle(w.event)
}
