# Changelog

What each release changed, newest first. Releases before 1.2.98 are in the git
history.

## 2.4.85

Changes since 2.4.81.

- **The streams pause once every window has been minimized for ten seconds.** Cameras are disconnected and their decoders released after the grace period, and connected again when any window is restored. The pause does not engage while you are listening to a magnified camera or talking to one, and a recording that is playing or being downloaded carries on. It applies where the platform reports a minimized window - Windows, macOS and X11, including an XWayland session under Wayland - while a native Wayland session and Android do not report it, so it stays off there. There is no setting: restoring a window reconnects in about a second. Adapted from PR #14.
- **Fixed:** the recording indicator no longer flickers grey and red with twenty-second recording segments. The lookback and active windows were widened to suit segments from ten to thirty seconds.

## 2.4.81

Changes since 2.4.72.

- **The main window's size and position can be remembered.** A new switch in Display settings, **Remember windowed size and position**, saves the wall's geometry while it is in an ordinary window and puts it back on the next start; full screen and minimized states are not recorded. A maximized window is remembered as maximized, with its normal rectangle kept underneath so unmaximizing returns there, and additional windows follow the same rule. Native Wayland remembers only the main window's size and the maximized state (additional windows remember only whether they were maximized). The switch is off by default and changes nothing until ticked; the hint under it shows the remembered size and position as they are saved.
- **Linux on Wayland can run through XWayland on request.** A new **Use XWayland under Wayland** switch in Display settings, shown only on a Linux Wayland desktop, starts the viewer as an X11 client through XWayland, so the main window and additional windows can be positioned and their size and place remembered. It takes effect on the next start; if no X server answers the start stays on native Wayland, and the trade-offs (fractional scaling may look softer, text entry uses the X11 path) are noted under the switch.
- **Start the wall at a fixed size** with `--size WxH` on the command line. It is a per-run override and is not written back by itself; with remembering on, the actual start geometry is sampled into the memory like any other, and later manual resizing replaces it.
- **Window geometry is now measured in desktop points**, independent of the interface scale: physical pixels divided by the display's scaling only. `--size`, the default window size and remembered positions mean the same rectangle at every interface zoom, and multi-display placement matches the displays in the same unit. Existing `xgvconfig.windows.json` files are migrated on load; the fraction and display rectangle are re-derived on the next placement.
- **Fixed:** on a native Wayland desktop with fractional scaling the window could open at half the monitor: winit reports an integer scale factor (2 at 133%), so eframe's monitor clamp turned a 2560×1600 display into 1280×800 points and shrank a remembered 1403×898 window. Native Wayland now skips that clamp and leaves the compositor's own bounds in charge.
- **Fixed:** on macOS the remembered window geometry stopped updating once a window had been zoomed: egui-winit reads the maximized flag only when a window is created, so the memory kept skipping sampling. macOS now treats a window as maximized when its frame fills a display's work area, so unzooming, moving and resizing are remembered again for the main window and additional windows.
- **Secondary windows no longer drift** when the interface zoom is not 100%: a remembered window is restored at the scale it was saved with, and a window moved between displays keeps its desktop position. Leaving full screen for the first time restores the same geometry the window would have started with.
- **Linux native packages.** The release now ships a `.deb` for Debian and Ubuntu and a `.rpm` for Fedora and the RPM family, alongside the universal tarball; Fedora users can also install and upgrade through the COPR repository `newxhbl/xgview`. Both packages install the same self-contained bundle under `/usr/lib/xgview` or `/usr/lib64/xgview`, link `/usr/bin/xgview`, and register the desktop entry and icons.
- **Android** shows only **Full screen** in Display settings; the desktop-only window controls and start-up/stay-on-top switches are no longer drawn there, since the activity owns the window.
- **Language packs were audited**: six unreferenced keys were removed, and `scripts/check-i18n.sh` now fails when an English key is neither asked for by code nor referenced by another message.

## 2.4.72

Changes since 2.4.56.

- **Optional PIN access control.** A new switch in System settings gates the actions that change the wall - settings, layout and camera changes, a tile's right-click menu, magnifying, and recording edits - while watching, paging and the live picture stay free. The configuration holds only a salted, stretched hash, never the PIN itself. An idle timeout can re-lock the wall after a set number of minutes (`0` keeps one verification for the whole run), the toolbar has a lock/unlock button, and a start-up switch can require the PIN before anything is drawn - streams and additional windows start with it. Turning the gate off or changing the PIN asks for the current one; **Lock now** closes the session immediately. Five wrong guesses buy a 30-second wait. The keypad answers a keyboard, a remote's DPAD and `BACK`, and touch.
- **Gated actions stay on the surface that asked.** Settings, layouts, magnification, the camera menu and a swap work the same in a secondary window as on the wall: the prompt appears where the press happened, the action runs on that window's page and camera, and the focus ring returns to the control the viewer came from. Cancelling restores it at once; an action that opens a panel lets the panel take the keyboard.
- **All PIN prompts open through one place**, so the intent, the owner and the focus to restore cannot disagree. A PIN that passes carries its intent into the frame's replay; the old session modes were merged into the one timeout, and a camera menu opened under a keypad is held back until the PIN checks out.
- **Fixed:** a wrong PIN was counted twice and locked the viewer out after three guesses instead of five.
- **Fixed:** a PIN prompt no longer wakes hidden toolbars when a direction key moves the focus ring, the start-up lock no longer draws page arrows over the black screen, and the portrait bar no longer shows a padlock.
- **Fixed:** the keypad gives the focus ring back after a gated action, takes the same keys from the remote as the other dialogs, and no longer shows a stale answer line after a real edit.

## 2.4.56

Changes since 2.4.51.

- **Secondary windows can edit their own custom layouts.** The pencil on the Custom page opens the grid editor on the window that pressed it. Confirm and Delete write through that window's borrowed page, Back returns to its Custom page, focus is handed to and recovered from that window's controls, and closing the window takes its editor with it.
- **Navigation scopes are declared once.** The wall and every secondary window build their navigation tables from the same declaration, so a panel added to one side cannot leave the other unable to walk it. A frame-end check names any registered scope without a definition; it caught a scope the combined-info dialog had never declared. Anchors for open panels are now resolved by the modal's owner instead of each dialog deciding for itself.
- **Swaps read differently from the cursor.** The rings and thumbnail marking a swap use the live-channel green at the focus ring's width, so a swap no longer resembles the remote's cyan cursor standing on a cell. The hint sits on the thumbnail, clear of the camera name, and flips above the picture near an edge.
- **Dragging no longer previews a turn the release refuses.** A sideways drag on a secondary window's grid is dropped when that window cannot change page, and a drag on a magnified window steps only through that page's cameras, as the keys do. At the first or last page the accumulated drag stays at rest instead of exposing the bare wall behind it.
- **Fixed:** a long press in full screen no longer holds the toolbars up just to show the swap hint, bringing a hidden focus ring back with them.
- **Fixed:** the keyboard in a secondary window's custom-grid editor is no longer discarded by the wall-only panel filter, and its focus hand-back no longer goes to the wall.

## 2.4.51

Changes since 2.3.69.

- **Multiple windows with per-page layouts.** A page can keep its own grid, and switched-off pages follow the first one; on a desktop, additional windows show a page each. Their page, full-screen state and position are remembered per camera group. Windows, macOS and X11 restore a window to the display it was left on; native Wayland keeps the window state and lets the compositor place it. Per-page grids need no windows, so they work in landscape on every platform, including Android; the upright view keeps its own single grid.
- **Camera tiles can be swapped by dragging.** Press and hold a tile, drag it onto another and release, in the same window or - where the platform supports it - into another window. Windows, macOS and X11 support cross-window swaps; native Wayland and Android swap within the one window. Swipes still turn pages, and Escape or a drop on a gap cancels a swap. The arrangement is saved with the group, and the settings camera list shows that same order: rearranging the list edits the wall instead of replacing it.
- **Window state is kept separate from the configuration.** Layouts and camera order live in the main file, while window position and full-screen state go into a small sidecar that is written at most once every 800 ms and keeps a backup copy.
- **Fixed:** the mouse cursor no longer stays in the grabbing shape after a cross-window swap on macOS, an in-window swap on Wayland no longer cancels as soon as it starts, and the swap gesture no longer leaves a stale drag behind when it is cancelled or a window closes.
- **Fixed:** on Android a touch long press no longer opens the tile's right-click menu, and the swap hint now appears in the portrait status bar as well.
- **Fixed:** a click that dismisses the settings panel no longer starts a tile swap on the wall underneath.
- **Fixed:** leaving the magnified picture no longer leaves its camera's audio playing on the grid. Removing or disabling the magnified camera from the settings panel no longer leaves its audio open either.
- **Fixed:** a secondary window no longer drifts up and left and shrinks on each start when the interface zoom is not 100%.
- **Fixed:** blanking the wall now blanks every secondary window too, and input in any window - the wall or a window - ends the blank. A blanked window stops decoding its streams and cannot be clicked or typed into while blanked.

## 2.3.69

Changes since 2.3.66.

- **Recordings are read on the recorder's clock.** Frigate's `ui.timezone` now times
  everything a recording names: the timeline, the days the calendar asks for, the corner
  clock of a playing clip and the name a saved clip gets. Daylight saving follows the date
  shown. A box that names no zone keeps the client's clock, and the blackout schedule
  stays local.
- **A directly connected camera is timed by its own clock.** ONVIF's
  `GetSystemDateAndTime` supplies the offset - read once at start and every half hour - so
  a tile shows the camera's time rather than the client's once the two are in different
  zones. A camera that has not answered yet still shows the client's time, and a failed
  refresh keeps the last offset.
- **Fixed:** an unknown zone name no longer replaces one already adopted, and a first clock
  request that fails during start-up is retried in seconds.

## 2.3.66

Changes since 2.3.53.

- **Media keys drive the wall on every platform.** Linux reads a remote straight from evdev, so the keys work without window focus and the zoom keys above X11's eight-bit limit arrive too. Windows and macOS register as a media session and Android feeds the activity's key codes into the same channel. Play/pause toggles a recording, the event and ten-second keys step through it, and a held volume or zoom key keeps stepping. The README lists what each key does and which ones the system keeps.
- **The interface scale is remembered.** A slider in Display settings sets it from 50% to 200%, alongside the Ctrl/+/-/0 shortcuts, and a shortcut writes its result back. On Android the display density now occupies egui's native-ratio slot instead of its zoom slot, which frees the zoom channel for the same scale without moving the picture's gutters or blurring it; a density change while the activity stays alive is followed as well.
- **Blackout can turn the display off.** Where the machine supports it, a new switch powers the monitor down during a scheduled blank and wakes it on input. The computer itself stays awake, and the switch is not offered where the display cannot be controlled.
- **The magnified picture no longer covers the toolbar and status bar on Android.** Both rows are painted on the overlay above the video surface as well, with the same widget identities, focus ring, spacing and touch targets as the wall's own rows, in landscape and upright. Dialogs raised over the picture stay visible too.
- **Fixed:** the connection switch was removed from a tile's right-click menu, where reaching for Picture fit or Stream could land on it and reconnect a working feed. It remains in the camera list, where a press is deliberate.
- **Fixed:** a settings panel no longer swallows single remote presses, a hold stops repeating when its device disappears, and the desktop keyboard's bare `+` / `-` step picture zoom on a magnified camera. Volume changes now show a toast in all three interface languages.
- **Fixed:** the evdev reader no longer panics when the viewer starts within the first second of boot, and a padded `XGVIEW_MEDIA_VOLUME` value is no longer mistaken for no override.
- **Fixed:** switching the bar pin back and forth no longer leaves black bands where the rows should be, and a surface that offers both opaque and transparent modes can no longer turn the transparent bar into a black sheet.

## 2.3.53

Changes since 2.3.38.

- **Smoother live pictures.** A live channel could stutter while the same
  camera's recordings played smoothly. The buffer that keeps a live picture's
  pacing steady was being spent on the first frame instead of held, and a healthy
  queue was then mistaken for a backlog and flushed once a second. Both are
  fixed: pictures now reach the screen at an even interval, at the cost of a
  fraction of a second of delay, which is the buffer doing its job. On Windows
  the system timer no longer rounds a picture's interval up either.
- **Smoother magnified picture and playback.** Both are painted on every screen
  refresh rather than on a timer, so a picture no longer stays up one refresh
  longer than the one before it. The grid keeps its timer, where the extra
  repaints bought nothing visible.
- **The tile menu follows what is on screen.** Magnified, Picture fit cycles the
  camera's zoom fit instead of the wall's grid fit, and Stream is left out
  because magnification pins the main stream. During playback the camera menu is
  not drawn at all; clicks, drags and paging still work.
- **Audio output opens only when it can be heard** - a magnified, unmuted
  picture - instead of holding an idle stream open on the grid. A failed open is
  remembered for that stretch rather than retried on every page turn.
- **Fixed:** paging to a group with no cameras no longer grows memory on every
  switch, and a suspended channel no longer hands its last frame back to the
  renderer.
- **Fixed:** the Debian kiosk installer installs the VAAPI driver it was supposed
  to, no longer confuses `non-free-firmware` with `non-free`, stays idempotent,
  and restarts without racing X or hanging up its own console.
- **Fixed:** the Linux restart button is drawn only where the session is
  authorised to reboot.
- **Fixed:** Frigate integration - main and sub are no longer reversed when the
  main size is unavailable, recordings refused a wide playlist range retry on a
  narrow one, a seek rebuilds its decoder from a fresh init segment, and a
  prefetched answer opens on the range the server sent.
- **Fixed:** opening a recording no longer flashes the previous camera's last
  frame.
- **Fixed:** recordings on Android no longer play in jumps, where one decoder
  released its whole output queue at once and only the last picture was ever
  seen.
- **Documented:** on Android 14 and newer, an unattended device can still sleep
  from `Settings.Secure.ATTENTIVE_TIMEOUT` even with the wake lock held; the
  README notes how to turn that timer off while provisioning.

## 2.3.38

Changes since 2.3.25.

- **Sub-stream inference from the main address.** Ticking the derive box now
  fills in the guessed sub address immediately and greys it out; unticking keeps
  what was filled in and makes it editable again. The bulk importer applies the
  same rule per channel, and shows the box whenever at least one channel's main
  address can be derived. A hand-typed sub address is never overwritten when a
  main address changes and changes back.
- **More cameras infer a sub stream.** Hikvision-style `/Channels/101` now
  derives for multi-digit channels too (1001, 1601), and rules were added for
  Reolink, EZVIZ, Xiongmai, Uniview, Bosch and Vivotek. Reolink cameras whose
  main stream is H.265 get an H.264 sub address, since that is all they serve.
- **Picture fit follows the wall's orientation.** The tile menu's next-fit
  label and the change it makes now act on the portrait aspect when the wall is
  upright, leaving the landscape setting alone.
- **Dialogs fit an upright screen.** Camera forms are clamped to the screen
  width, address fields fill their column, and the edit dialog is a little
  narrower. Landscape screens keep their previous width.
- **Greyed-out controls stay out of the keyboard walk.** Disabled buttons no
  longer take focus via the arrow keys; the walk hands focus to the next live
  control instead.
- **Fixed:** the magnified OSD on Android now reports the main stream's real
  resolution instead of `?x?` or the sub stream's leftover size, for cameras
  whose RTSP description carries no picture size.

## 2.3.25

Changes since 2.2.106.

- **Custom layouts.** Beyond the built-in grids, four user-defined layouts can
  be saved and switched from the toolbar. Each is a rectangular grid up to 7x7
  whose cells can be merged into larger ones and split again — by button or by
  dragging across them on a touch screen — and the editor previews the result
  before it is saved. 5x5 and 6x6 are simply sizes you can set, not fixed
  presets.
- **Clean View.** Settings → Display can hide the toolbar, status bar and the
  routine tile overlays after a while idle, in full screen or in a window, with
  the delay you choose. A click or a key brings them back; connection errors and
  the recording indicator are never hidden.
- **A recording indicator on live tiles.** For Frigate cameras a small square
  beside the live dot turns red while the camera is being recorded and grey when
  it is not, so a missed recording is visible on the wall at a glance.
- **Right-click a tile** on a desktop for Edit, Delete, Picture fit, Stream and
  Connection — the menu shows the state each switch will move to.
- **Bulk camera import.** The Manual page can add every camera from one
  recorder at once, using a name prefix, main/sub address templates and a
  channel list such as `1-4,7,9-11`. Cameras already present are reused across
  groups.
- **An easier-to-read camera list.** Alternating row shades, names and RTSP
  addresses that truncate with a tooltip instead of spilling over, and the
  edit and delete controls on separate lines.
- **Incoming bitrate** — current and 60-second average — is shown in About.
- **Russian interface**, selected from the same Language picker as the other
  packs. A pack that translates only part of the interface still falls back to
  English for the rest.
- **Connection failures are named in every language.** A tile now says *rejected
  credentials*, *timed out*, *unreachable* and so on instead of an English error
  string, whether it is retrying, reconnecting or has given up.
- **Fixed:** low-frame-rate streams that arrived in bursts no longer hold one
  picture and then jump, and an 8x replay no longer loses two thirds of its
  speed to a decoder output wait; dragging across cells to merge them now works with a
  finger as well as a mouse; and a right-click menu no longer flickers when the
  same tile is clicked a second time.

## 2.2.106

Changes since 2.2.98.

- **Live pictures keep the rhythm of the wire.** A low-frame-rate camera that
  sent its pictures in bursts - a twelve-frame doorbell delivering eight at
  once - no longer holds one frame and then jumps. Each live picture is placed
  on the clock its timestamp names, and that clock learns the stream's frame
  interval so a wandering timestamp or a bursty wire cannot make it run at a
  speed of its own. A lead that widens while frames arrive late and narrows
  only after a calm absorbs the jitter.
- **Android hands frames over by feed rate, not by the gap between pictures.**
  A batch leaving a slow decoder no longer loses all but its first frame.
  The doorbell's decoder is asked for low latency, with a fallback for decoders
  that refuse the request and a reorder check for streams carrying B frames; a
  failed start is no longer mistaken for a refusal that disables the option
  for the whole process.
- **A crowded picture queue is now cut at a key frame.** Dropping its oldest
  non-key frame orphaned everything predicted from it; what remains keeps a
  whole reference chain. Switching channels also clears the sound waiting in
  the audio queue.
- **Sound is back to the lowest delay the device allows.** A shorter playback
  track was measured and then removed, as were four other attempts to move the
  picture's delay into the audio path. Decoded sound is written as it arrives
  again with a half-second device buffer. The remaining picture-to-sound gap
  was measured on three devices and in Frigate's own player and comes from the
  recording and the Android audio chain, not from this viewer.
- **Fixed:** the low-latency refusal check now looks only at configure time,
  and a no-op in the reorder test was removed.

## 2.2.98

Changes since 2.2.84.

- **Recordings can be saved as clips.** Playback gained a download action that
  asks the box to export the current recording and saves the result to the
  device; the save window reads the same in portrait and landscape, an
  interrupted save leaves no half-written file behind, and the viewer no longer
  aborts on its way out.
- **A magnified portrait picture has its control strip beside it**, no longer
  floating over the picture: the strip keeps a band of its own for as long as
  the picture is magnified, so it no longer covers the image or intercepts a
  pinch or a tap.
- **The focus ring is consistent across the strip and both orientations.** The
  confirm key and Down light the ring, Up and Back hand the keys back to the
  picture, and a turned strip is walked with Left and Right. A ring follows a
  switch between live and recording, between the microphone and the handset,
  and across a row whose controls come and go. Leaving a picture with no ring
  now takes one Back.
- **Waiting for a recording no longer shows the live controls.** While the box
  answers, the strip shows one turning mark and the arrow and confirm keys are
  held, so a stray press cannot start a call or ask a second question against a
  picture that is about to change.
- **A portrait wall keeps its own page and cursor**, independently of the
  landscape side and across a restart; older configurations keep the page they
  had, and a turn of the device no longer clamps a third page away.
- **An empty wall cell now says so** instead of looking like a camera that
  failed to load.
- **Android leaves the system's call volume alone.** Playback volume is now a
  ceiling the viewer sets rather than the app pushing the call stream to its
  maximum, so the on-screen slider makes a difference; the microphone and
  playback waveform gains are unchanged.
- **The Settings shortcut names are localized**, and now list the keys the
  viewer actually has - Space as a confirm key, Backspace and the remote's Back
  as Back, and the number keys 0 through 9.
- **Fixed:** a Chinese language line whose value had swallowed a second copy of
  itself drew a key name on screen; the i18n check now catches that shape of
  paste error. Also fixed a grey speaker for streams that carry no audio track,
  and assorted wording and documentation corrections.

## 2.2.84

Changes since 2.2.69.

- **One file window for import and export on every platform**, drawn by the
  viewer instead of the system picker. It works with arrows or a remote, stays
  clear of the picture on a television, asks before overwriting, and shows only
  files of the right kind.
- **Android exports go to `Download/xgview`** and wait for storage permission;
  the first export after a grant no longer fails.
- **An Android 11+ device can import a configuration copied onto it** - the
  About tab offers the system's *All files access* setting when needed.
- **Fixed:** a stalled hardware decoder no longer holds up other cameras; Back
  and Esc close the file window; an empty folder no longer blocks the keyboard;
  the import/export hints are shorter.
- **A device that cannot draw the wall now explains why on screen** - the
  graphics support the viewer needs, the level this device has, and a button to
  quit - instead of hanging on a black picture.
- **Fixed:** a failed save is retried instead of being forgotten; a camera that
  gave up reconnecting comes back when the app returns to the foreground; an
  import keeps the sound, audio and power settings; a failed save no longer
  leaves a permanent error banner.

## 2.2.69

Changes since 2.1.88. **On Android a magnified 1080p picture plays at its full
frame rate again: the decoder hands every frame straight to the display instead
of the wall copying it back out of the decoder's buffers, which had cost more
than a frame's whole budget.** A magnified 1080p channel now runs at about 25 fps
where it managed 18.6, and fast playback is fast rather than stuck at the
stream's own rate. The wall still paints everything it always did - the four OSD
corners, the bar, the timeline, the focus ring, the toast and the one-point frame
around a full-screen picture - on a see-through layer over the picture, at the
same pixels as before. The desktop, and a device that refuses a surface, keep the
older path unchanged; `docs/DevMemo.md` §71 covers how the layers fit together.

### The rest of the line

Most of what follows is that new front end being brought up to the old one
rather than a change in what the viewer does. Where it shows:

- **An idle wall no longer redraws sixty times a second**, and the wall repaints
  at the rate its streams run at. Ten 640x480 channels on the kiosk box came
  down from 80% of a core to 70%.
- **The picture arrives instead of flashing, aborting or staying black**: on a
  camera step and on a return to the app, on a tile pinned to the main stream,
  and on magnifying one - which also moves that decoder onto the surface at once
  rather than stuttering until an unrelated retry reopens the stream.
- **On Android an import or an export uses the system's file picker**, an
  exported configuration keeps the extension it should, the interface comes up in
  Chinese again, and the soft keyboard no longer drops by itself on a television
  box.
- **A replay plays at the speed it was asked for.** Eight times a recording's
  rate asks for some two hundred pictures a second, and both paths were handing
  over every one of them: a surface shows sixty a second and holds the codec's
  buffers until it has, and the older path pays a readback and a repack for each.
  Only the pictures a screen can show are handed over now - on the kiosk box a
  1080p replay went from three and a half times its recording's rate to eight.
- **A replay's clock keeps up with its picture.** The timeline and the time under
  the bar stayed on the moment the recording was opened for as long as it played.
- A window started full screen hands back a windowed size when it leaves it.

**Update (2026-11-12)**: the system file picker on Android is gone, and so is
the third-party egui dialog library whose labels this and earlier releases
translated. An import on every platform now uses the viewer's own file window
(`app/file_picker.rs`), while an Android export writes straight into the public
`Download/xgview` folder without opening a window; the `file-dialog-*` keys and
the SAF shortcut have been removed. The notes above describe what was true at
2.2.69 and are kept as the record of that release.

## 2.1.88

Changes since 2.1.66. **The timeline's arrows walk the whole recording now -
across the gaps where a camera was off, and all the way to either end - and a
drag to the end of the band plays the moment it was dropped on.**

### Walking a recording with the keys

- **Left and Right cross a gap instead of stopping at it.** A camera that was off
  for a night left a wall in the strip: every press landed back where it started.
  The arrow goes to the next stretch in that direction now, and holding it walks
  through the night rather than bouncing off it.
- **The arrows reach the ends of the recording.** Holding Left used to stop at
  the left edge of what had been read and stay there for as long as the key was
  held. It reads what is behind that edge and carries on, and comes to rest at
  the first moment the camera recorded. The far end behaves the same way.
- **Holding a key walks the strip evenly.** It used to jitter between two
  moments, or spring back to where the press started.
- **The bar's step buttons and the keys are one walk.** They were two, and only
  one of them knew about the gaps.
- **A step onto the last second of a stretch is played rather than refused.**

### The end of the band

- **Dragging to the end of the band plays from where it was let go.** It used to
  land up to a minute earlier and then play forward through it, or spring back to
  where the drag had started.
- **The band ends in one piece.** A small separate piece was drawn at its end,
  which read as a gap where there is none.
- **A moment the box has nothing for no longer moves the picture somewhere
  else.** It could take it to the next recording after the picture - hours away -
  the instant a seek was refused.
- **A drag into a gap goes to the nearest picture**, rather than back to where it
  started.
- **The band reaches the picture at the live edge**, instead of stopping a file
  short of it, and a recording that reaches the edge keeps playing instead of
  waiting there.
- **Pressing play at the end of a recording plays it again.**
- **The event marks stay on the strip** after jumping to the last event and
  pressing the button again.

### Faster, and the bar over the picture

- **Dragging back through history fills the strip in sooner**, and asks the
  server about less of it.
- **Moving within a recording starts sooner**, and a recording's days are read as
  it opens rather than when the calendar is first pressed.
- **The bar over the magnified picture names its controls on hover**, and its
  plate is 40% transparent.
- **A seek made while the picture is held shows the frame it lands on.**

## 2.1.66

Changes since 1.5.118. **Frigate recordings can be watched on the wall, and the
timeline is a remote you can drive.** Live viewing is unchanged.

### Watching a recording

- **A Frigate camera can play back its recordings.** A tile that used to show
  only the live picture can now open the camera's history at a chosen moment,
  and go back to live when you are done.
- **Cameras imported by 1.x need one re-import before playback appears.** Older
  configurations do not say which Frigate camera an entry belongs to, so the
  recordings button is not offered for them. Re-import the server once from the
  Frigate page and press **Update**; the camera is refreshed in place, keeping
  its name, aspect ratio and tags, with no duplicate added.
- **The picture follows the timeline.** Hold the strip to stop the picture, drag
  to the moment you want and let go to play from there. A short jump comes back
  almost at once, and the picture stays on the screen while a far-off moment is
  being fetched.
- **A recording has its own bar**: play and pause, speed, jumps to the previous
  and next event, ten seconds back or forward, timeline zoom, the calendar,
  picture fit, sound and the way out. On a phone held upright the controls wrap
  onto two rows.
- **Playback carries on past a gap.** Where a camera stopped recording, the
  picture picks up at the next stretch instead of stopping or reporting a broken
  stream. Pressing play after the end means "keep going", not "back to today".
- **A recording that breaks resumes at the picture it had reached**, rather than
  jumping back to the beginning of the stretch.
- **Speed is 1x, 2x, 4x or 8x**, and the number on the control is the speed the
  picture is really playing at. Only 1x carries sound; faster playback is silent.
- **The tile's corners describe a recording**: a triangle while it plays and
  pause bars while it is still, the word `Playback`, the speed when it is not
  1x, the server the recording comes from, and the moment the picture is of. A
  rate that has not been measured yet is a dash instead of a zero.

### The timeline and the calendar

- **The strip slides under a cursor that stays in the middle.** Recorded
  stretches draw as one band rather than a row of dashes, events are marked on
  the same band, the times sit above the strip and the moment under the cursor
  below it.
- **The strip has six levels**, from two minutes to a whole day and then the
  calendar. Zoom with the control, a right press on the strip or two fingers;
  both sides of the strip keep filling in as it widens, so looking back is no
  longer limited to the first hour.
- **The calendar is a row of days you can go to**, with keys, mouse or remote.
  Its days are counted in the viewer's own time zone: a recording made late on
  the 31st is no longer missing from the list.
- **Dragging into history the viewer has not read yet no longer leaves half the
  strip blank** or shows a "stream failed" message over a working camera.
- **Controls with nothing beyond them dim** - the zoom keys at either end of the
  strip - and the keyboard focus skips a dimmed control instead of stopping on
  it.

### Keys, pointer and the wall

- **Down puts the remote on the timeline**, Left and Right walk it, faster while
  held, and Up hands the keys back to the button they came from. Mouse and touch
  leave no focus ring behind; the ring the keys draw is the same one the rest of
  the bar uses, and it returns to the button it left.
- **Esc and Back close a panel without waking the chrome UI** that full screen
  hides, and handing focus back up from the timeline does not bring it up
  either.
- **Double-clicking a tile to magnify it works again in full screen**, including
  after returning to the grid.
- **The date button's text turns with the picture** in portrait, and the date
  strip can be driven by keys and mouse as well as a finger.

### Fixed

- **Going from 8x back to 1x no longer freezes the picture**, and dragging back
  to replay after a fast playback really plays at the speed shown on the
  control.
- **The OSD marks line up with their text** on both Chinese and English lines,
  and the play and pause marks are the same size as the live dot.
- **A quick series of drags, a seek into a gap and a dropped connection no
  longer leave the picture stuck**; playback picks up where it left off.

## 1.5.118

Changes since 1.5.77. **Nothing on screen changes: this release is the code
rearranged.**

- **The streaming pipeline and the main window are split into the files they are
  made of**, and the parts that had been written out several times are one
  function each. Nothing is meant to behave differently - if something does not
  work as it did before, that is a fault in this release.
- **A camera is told the truth about the stream it is sending.** The receiver
  report sent back to it carried a sequence number that never left zero, so a
  link losing packets looked clean from the camera's end.

## 1.5.77

Changes since 1.5.60. **The wall comes back by itself after a reboot, and a
camera that will not take its password says so instead of trying forever.**

### Starting by itself

- **The wall returns to the screen after a reboot on Android**, even when a
  launcher gets there first. It used to start once and lose that race in
  silence, so the box came up showing the launcher and stayed that way.
- **A start the system drops is tried again**, and one that lands in a process
  that has already been used recovers instead of leaving a window that never
  draws.
- **A device that failed to start once no longer keeps choosing a graphics
  backend that cannot work on it**, which used to keep it off the screen until
  the next release or a changed ROM.

### The picture comes back with the window

- **Returning to the viewer retries its cameras at once**, instead of waiting
  out a delay that grew while the app was in the background.

### A camera that refuses its password

- **The channel stops and says what happened** - the tile shows the `401` the
  camera answered - instead of counting down to the same refusal for as long as
  the viewer watched it.
- **Correcting the password reconnects the camera at once.** It used to need a
  page turned away and back before the new password was ever used.
- **A channel that gave up no longer leaves "switching to…" on the tile.**

### Fixed

- **A camera the machine cannot decode no longer takes the wall down.** A
  channel whose decoder would not open could freeze the picture and then panic.
- **Streams from Frigate and go2rtc play properly**, where four of the fields
  their MP4 segments carry were being read from the wrong place.
- **A broken or hostile stream can no longer freeze the viewer or crash it.** It
  could make the viewer allocate its way out of memory, spin, or panic.
- **A configuration interrupted while being saved comes back one change out of
  date rather than with no cameras on it.** The previous version is kept beside
  it and used when the file cannot be read.
- **A password typed into a camera's address no longer appears in the log.**
- **A login the viewer cannot send fails the session instead of the program.**

### Smaller

- **The downloads are smaller**, and a viewer left in the background no longer
  accumulates measurements it will never read.

## 1.5.60

Changes since 1.5.47.

### Talking back to more cameras

- **The microphone now works on more cameras.** Cameras that do not offer the
  standard back channel are reached another way, so talking back is no longer
  limited to the ones that do.
- **The camera's speaker can be tried before it is trusted.** A test tone plays
  from the settings, so you can hear whether anything is connected to the
  speaker before relying on it.
- **The form says how a camera's speaker is reached**, or that it is not to be
  tried at all.

### Sound

- **The camera's sound is louder on Android**, where the call path used to play
  it quieter than other audio.
- **The voice sent to the camera is louder on Android**, so the camera's speaker
  is easier to hear.
- **Opening the microphone no longer silences the camera's sound.** It used to
  stay silent until the sound switch was toggled; it now keeps playing.

### Fixed

- **The test tone answers in the manual add form**, and its result is shown
  there instead of hidden behind the dialog.

### For go2rtc users

- **A bridge is included** so go2rtc can speak to the same cameras. See
  `scripts/go2rtc/config/foscam_bridge.py`.

## 1.5.47

Changes since 1.4.98. **You can hear the camera, and talk back to it.** The
magnified picture's bar gained a sound switch and a microphone: the camera's
audio is played through the machine's own output - G.711 everywhere, AAC through
FFmpeg on the desktop and `AMediaCodec` on Android - and the microphone is sent
to the camera. The bar itself was rebuilt so a remote can walk it, and gained the
picture fit and the quarter turn.

### Hearing the camera

- **The magnified camera can be heard.** Its audio track is decoded and played
  through the machine's own output, from an RTSP stream or an MSE one.
- **The sound switch appears only for a camera that reports an audio track**,
  and the settings volume row drives the same switch. Off until it is turned on.
- **On Android a call takes the voice-communication path**, so the platform's
  echo canceller has the reference signal it needs. Elsewhere a call is full
  duplex unless the Audio tab makes it half duplex - the camera's sound muted
  while the microphone is open, for a machine whose microphone sits beside its
  speaker.
- **The output device and the microphone can be chosen.** A machine with one
  sound card needs nothing; a kiosk with a USB dongle and a television on HDMI
  does, because the system's default is not always the one with a speaker behind
  it. Settings → Streams lists the platform's own devices beside a "system
  default", the choice is remembered, and a device that is no longer there falls
  back to the default rather than leaving the viewer silent. Android has no such
  list - its routing is the system's, on the voice-communication path the echo
  canceller needs - so the rows are not drawn there.
- **A device that is opened and then never plays is not kept.** A machine whose
  default output accepts the stream and plays silence - a kiosk with no sound
  server is where this was found - no longer looks like a working device: the
  sound is left off and a line is written to the log.
- **The Linux package brings ALSA with it.** The viewer needs `libasound2` to
  start now that there is an audio path, which every desktop has and a minimal
  image may not, so `install.sh` installs it through the system's own package
  manager before it copies anything. A machine with no sound *card* is
  unaffected - it has the library and simply has nothing to play through.

### Talking back to it

- **The picture's session carries the picture.** It used to take the back channel
  the moment a tile was magnified and write a silence packet every 20 ms for as
  long as the tile stayed magnified - 70 kbit/s of nothing, and the camera's
  speaker held by a viewer who was not talking.
- **Whether a camera can be talked to is asked on a connection of its own**, and
  the answer is remembered: the microphone appears without the picture having
  asked anything, and magnifying a camera no longer reopens its session.
- **A call is a session of its own**, opened when the microphone is pressed and
  ended when it is released. A camera that refuses that shape of session gets the
  old arrangement instead, and that is remembered for the run.
- **A call no longer dies after half a minute.** A camera drops a session that
  never sends it anything, however much audio is going the other way, so the
  viewer now says it is still there at intervals for as long as a call is up.
- **Hanging up is immediate.** The camera is told and the connection dropped
  rather than waited on - one of the relays in use never answers, and the wait
  made hanging up take ten seconds.
- **A call ends on the handset, on `Esc` / `BACK`, or by leaving the camera**,
  and the bar is modal while the microphone is open: a press that would put it
  away leaves it, a panel opening over the wall no longer takes it down, and the
  picture keeps playing under all of it.
- **The first press asks the system for the microphone** - `RECORD_AUDIO` on
  Android, the privacy prompt on macOS, where the bundle now declares what it
  wants it for. A device with none says so and the picture carries on.

### The magnified picture's bar

- **Rebuilt on egui's own buttons**, so a remote can walk it like any other row
  of controls - the seat it opens on, the arrows that step onto the first
  control, the selection ring drawn only while the remote drives it.
- **The picture fit is cycled from an icon** and named in the middle of the
  picture; the wall's own landscape and portrait fits are untouched.
- **The quarter turn is the configuration's**, not the camera's: the picture
  stays upright until the bar turns it, and the choice is remembered per
  configuration.
- **Up and away on a tap.** Upright and unturned the bar is up from the start and
  stays; turned, or in landscape, it is asked for. A press that lingers, a drag
  that does not turn the page and a pinch leave it alone, and a double press is
  still the way back to the grid.
- **The wall's own bars stay away while the magnified bar is in use.**

### A frame that runs long says so

- **`XGVIEW_FRAME_MS` names a threshold in milliseconds.** A frame at or over it
  writes one line to the log - how long it took, and what was being drawn: the
  wall, a panel and which page, a magnified picture, a call - at most once a
  second, with the frames it swallowed counted into the next line. Off unless the
  variable is set.

## 1.4.98

Changes since 1.4.90. **The settings list edits and removes the camera it
shows**, and Android hands the wall its orientation again whenever it comes
back to the screen. The About page ends with the machine it runs on - memory,
processor load, the operating system and the viewer's own uptime. The Debian
kiosk guide gained `xgr`, a restart the tty1 getty does not cancel.

### Editing the camera the list shows

- **The entry, not the identifier.** The edit window, its save and the remove
  confirmation resolved the camera by identifier alone, which returns the first
  entry in file order. A camera that sits in more than one group - or a
  configuration written before entries got identifiers of their own - was then
  opened and written in the first group, and removing one removed every entry
  sharing that identifier. The list now hands the entry's slot over, so the
  title, the form, the save, detach and the removal all act on the row that was
  clicked.
- **A new entry gets an identifier of its own** when the incoming one is
  already used, so an import into a second group can be told apart from the
  entry it was copied from.
- **The reorder list labels its rows through the active group**, which is the
  list it is showing.
- **The remove question names the group too.** With more than one group, the
  confirmation's heading says which group the camera is leaving, as the edit
  window says which group it is in.

### Android: handing the orientation to the activity on screen

- **No sibling activity beside the running wall.** Returning through the
  launcher could start the other orientation's activity; that sibling was then
  destroyed and cleared the static instance the native side talks to, while the
  activity actually resumed never registered itself - so orientation requests
  found nothing, the call reported success all the same, and the old
  orientation was remembered as sent.
- **The resumed activity owns the static again**, asks the native side to
  resend the orientation it is laying out for, and the launcher brings the
  running class back rather than starting a second one. A request that found no
  activity is retried instead of cached.

### Switching groups

- **The wall comes back whole.** A magnified viewport belongs to the wall it was
  opened on: switching groups leaves it behind, and the group arriving comes up
  on its own page and focus rather than magnified on whatever camera sits at the
  same channel index there.

### The machine on the About page

- **Memory, CPU, the system and the uptime.** The page ends with what the
  machine is doing: memory in use of the memory installed, the processor load,
  the system as it names itself - `Windows 11 Pro 26H2`, `Debian GNU/Linux 13
  (trixie)`, `macOS 13.2.1`, `Android 14` - and how long this viewer has been
  running. The numbers are re-read at most once a second while the page is
  open, and nothing is read while it is shut.
- **Every platform answers, and says so when it cannot.** Memory and load come
  from `/proc` on Linux, `GlobalMemoryStatusEx` and `GetSystemTimes` on Windows,
  and the Mach host statistics on macOS; Android reports its memory and its
  system, but no processor load - its applications are not allowed to read the
  counters - so that line is left out there. A reading the platform cannot give
  is drawn as `--` rather than as a zero.

### The kiosk's short commands

- **`xgr` restarts the wall.** A plain `systemctl restart monitor` is canceled
  with this unit: the stop half runs `ExecStopPost`, which starts
  `getty@tty1`, and the start half is then queued against a tty1 the getty
  already owns. `xgr` stops the service and that getty, clears the failed
  state and starts again. The installer writes it beside `xgs`, and the guide's
  command table, file list and VNC section point at it.

## 1.4.90

Changes since 1.4.81. **The magnified picture carries a bar of its own, with a
fit of its own.** A press in the band the top and bottom bars would use brings
up a floating strip inside the magnified viewport - the picture fit, laid out in
the picture's frame and turned with a portrait wall's picture - and the fit it
edits is the viewport's own, kept apart from the wall's landscape and portrait
fits. Android 8.x devices no longer keep the old surface when the wall turns,
and the notch is kept clear whichever way up the device is.

### The viewport's bar

- **A press in the band, or the confirm key, brings it up.** The band is the one
  the top and bottom bars use - their depth, where they were, while they are
  away - so the same press that wakes those bars brings this one instead; with
  the bars on screen it is the same depth just inside the tile.
- **It belongs to the picture.** The bar is drawn on the wall rather than added
  as a panel, so it never wakes the bars or resizes the picture under the
  finger. It turns with a portrait wall's picture and is walked with
  `Left`/`Right` and `Enter`.
- **A press outside takes it down, a press on it does not.** Eight seconds after
  the last press it goes; `Back` takes it down first and the magnification after
  it. One press outside closes the bar and leaves the magnification standing;
  two quick presses still put the viewport back. A tap on the bar itself works
  the same over a pushed-in picture.
- **The picture fit it edits is the viewport's own.** A camera carries one fit
  for the magnified view - the camera's own ratio until the bar's control is
  used - kept apart from the landscape and portrait fits that dress the tiles on
  the wall. The control names the fit in full - Original, Portrait, Stretch,
  Contain - and is measured in the bar's font, so a longer language gets the
  room and a short one does not leave an empty button.

### Android 8.x and the notch

- **A turn rebuilds the surface on Android 8.x.** The wall turns with the
  picture instead of keeping the old buffer geometry, which that Android
  generation never refreshed on its own.
- **The notch is kept clear whichever way up the wall is.** A portrait wall
  reserves the strip on the side the notch is on, including upside down; the
  landscape wall keeps its side clear too.

## 1.4.81

Changes since 1.4.70. **The picture can be read off the wall.** A magnified tile
can be pushed in further - a pinch or a wheel zooms it up to eight times and a
drag moves it - so a face or a number plate is legible where it stands, without
pulling a second stream or leaving the wall. A tile can be pinned to its main
stream for the camera worth watching closely, and the focus ring became the
aiming cursor it was meant to be: drawn while the wall is being driven, and out
of the way when nothing is aiming.

### Reading detail off the magnified picture

- **A pinch or a wheel pushes the picture in.** Inside the magnified view a
  two-finger spread - or a trackpad's pinch, or a plain mouse wheel - zooms up to
  eight times, about the point between the fingers or where the pointer is. A drag
  moves the picture, a wheel turned back the other way unwinds it, and closing the
  fingers gives the whole picture back.
- **A drag pans rather than pages.** While the picture is pushed in, a drag moves
  it instead of stepping to the next channel; the channel after this one is the
  toolbar's arrow or the page keys. Leaving the magnified view, or stepping to
  another channel, gives the picture back whole.
- **The wheel belongs to the picture.** A wheel turned over it zooms the picture
  and does not bring the toolbar and the status bar back in full screen, where any
  other input does.

### A tile pinned to its main stream

- **A stream switch on the camera's row.** Beside the connection button sits a
  second one reading `● Sub` or `● Main` - the tag a tile's corner already shows.
  A press swaps the two: every grid tile pulls the cheap sub stream, and a camera
  pinned to `● Main` pulls its main stream in the grid instead, for the tile worth
  watching closely while the wall stays a wall. It is drawn only where the camera
  has a second address to pull, and magnifying a tile pulls the main stream
  whichever way its pin is set.

### The focus ring is the aiming cursor

- **Drawn only while the wall is being driven.** The ring no longer tracks every
  input. The arrows, `Back` and the keys that open the bars bring it up, `Enter`
  and `Space` while the wall is what they act on, and a click on a tile places it;
  eight seconds without any of those takes it down, on a clock of its own rather
  than the bars' timeout. A wall nobody has touched yet - a fresh start - has none
  at all.
- **A page turn is not an aim.** The page keys, the toolbar's page arrows and a
  swipe change the picture rather than the ring - all three behave alike - and a
  layout that re-places the focus under the viewer takes a showing ring down with
  it. The bars are the only connection the two have: the ring goes down as they
  hide and comes back as they appear, and a wall driven in full screen with the
  bars away keeps its ring.

### Smaller changes and fixes

- **A page key no longer hands the ring to the toolbar.** `PageUp` / `PageDown`
  turn the page from wherever the focus is, but only a focus that was standing on
  a page button follows the turn at the edge into the other one - the turn is what
  took the button it stood on away. A tile's focus, or a focus elsewhere in the
  bars, turns the page and stays where it was put. A click on the button and
  `Enter` on it behave as before.
- **A Debian kiosk guide** walks a minimal Debian 13 install through to a
  full-screen wall under systemd, with Docker for Frigate and Home Assistant, and
  ships a one-shot `scripts/debian-kiosk.sh` for the setup itself.
- **A couple of settings hints were trimmed**, and the Android import hint now
  names both files an export can land as: `xgvconfig.seal` when it is sealed,
  `xgvconfig.json` in clear.
- **The code keeps to the Rust 1.80 it declares**, in place of an `Option` helper
  that only arrived in 1.82.

## 1.4.70

Changes since 1.4.40. **The wall can be stood upright.** A phone or a tablet
carried around rather than mounted gets a portrait layout of its own - its own
grids, its own picture fit per camera, an on-screen display that turns with the
video, and a wall that comes back the way it was left. A configuration carried
between machines is sealed far more cheaply than before, with a key schedule
small enough for the embedded players that import it.

### A portrait wall

- **An orientation button on the toolbar.** Where the device can stand upright -
  a phone or a tablet, not a television, which has no upright - the toolbar turns
  the wall on its side and back. The settings panel and the layout picker are
  landscape shapes: an empty upright wall says to turn back rather than offering
  to add a camera, and the orientation button is the way to them and back.
- **A grid, a page and a focus of its own.** Upright the wall is one column of
  one to four rows, chosen with the digit keys `1`-`4` or the toolbar's numbered
  buttons. It is held apart from the landscape grid, and per group, so turning
  the device never overwrites what was chosen for the other way up.
- **The picture fit is per camera and per orientation.** The picture-fit button
  on the upright bar lists the cameras on the page with the fit each is drawn at
  - original, stretch, 16:9, 4:3 or 1:1 - and a press moves it on. A camera can
  be stretched in landscape and kept at its own ratio upright, the two choices
  not touching.
- **The on-screen display turns with the video**, so a rotated picture keeps its
  text reading left to right, and the page arrows float at the left and right
  screen edges, which a narrow bar has no room for. They follow the keys as well
  as a press, on the same page-and-channel step the landscape arrows take, so a
  magnified tile turns the channel there too.
- **The wall comes up already turned.** The orientation is remembered and the
  launcher starts the matching activity, so the wall does not appear landscape
  and rotate after it has drawn.
- **The picture-fit and back-grid buttons swap places while zoomed**, so the
  button that leaves the magnified tile stays in the same spot either way up.

### Combined on-screen items, and a clock

- **Four combined slots.** A tile corner can now stack the items you pick in one
  of four **combined** slots beside the single items it already offered, the
  first of them shipping with codec, fps and format. The chosen items are drawn
  in the order they are listed, and any left empty are skipped rather than shown
  blank.
- **A date-time item** joins the list, so a corner can read out the date and the
  time.

### Sealing a configuration without the memory

- **PBKDF2-HMAC-SHA256 under XChaCha20-Poly1305.** The passphrase-sealed export
  stretched its key with scrypt before, which at the parameters it needed asked
  for around a gigabyte of memory - more than an embedded player has to spare,
  and enough to drive it into swap and freeze the wall. The key schedule now
  costs about a megabyte, and the seal is written as `xgv-seal/v1:`.
- **Sealing and opening happen off the UI thread**, so a configuration no longer
  blocks the wall while it is encrypted or decrypted - the stall that had been
  ending the viewer with an ANR on Android.
- **A clear `xgvconfig.json` is still read on import**; age-sealed files are no
  longer recognised.

### The configuration file has a name of its own

- **`config.json` is `xgvconfig.json` now**, and a sealed export
  `xgvconfig.seal`, so the file names the program it belongs to. An existing
  `config.json` is not migrated.
- **A change is written sooner**, the debounce ahead of a save shortened.

### Smaller changes and fixes

- **How long the bars stay in full screen is a setting.** The **Display** tab
  holds the idle timeout before the toolbar and the status bar fade; `0` keeps
  them up for good, where they had hidden under any timeout.
- **The bars scale together in both orientations**, and the landscape page
  arrows are chevron buttons now, as the upright ones are.
- **The portrait aspect picker reads the camera through its group.** It had
  reached into the file's camera array with the cell index, which counts only the
  enabled cameras of the group in use, so it could show - and set - the fit of
  the wrong camera; the lookup goes through the group's slot map now.
- **The dialogs share one title bar**, so the windows opened from the wall frame
  the same way.
- **The file dialog keeps the focus it takes**, so a file name can be typed and
  the list's quick search no longer steals the keys; the focus ring itself is
  left out of the way of a pointer's click.
- **Wording and plurals** across the language packs are tidied, and the test
  targets no longer emit warnings.

## 1.4.40

Changes since 1.4.30. **The wall is no longer limited to square grids.** Nine
mixed layouts - 2, 3, 5, 6, 7, 8, 10, 12 and 13 cells - join the four square
ones, chosen from a graphical picker on the toolbar. The digit keys now select
by cell count rather than by grid size.

### Nine more layouts

- **A large cell beside smaller ones.** The new layouts pair a primary cell with
  a ring of smaller ones, so a wall can give one camera the room it needs
  without giving up the rest. The four square grids - 1x1, 2x2, 3x3 and 4x4 -
  keep their own toolbar buttons; the nine mixed ones live behind the toolbar's
  `…` button, which shows the number of the layout in use.
- **A picker of numbered thumbnails.** The `…` button opens a modal, the way
  *Add devices* is: each layout is drawn as a thumbnail of its own grid with its
  viewport count over it, three to a row. It is a focus list like the other
  windows - the arrows walk it, `DPAD_CENTER` selects and `BACK` closes - and
  the focus returns to the button it was opened from.
- **The digit keys select by cell count.** `1` is 1x1, `2` the two-cell layout,
  `3` three cells, `4` 2x2, `5` five cells, `6` six, `7` seven, `8` eight, `9`
  3x3, and `0` the ten-cell layout. The 12-, 13- and 16-cell layouts have no
  digit and are reached from the picker or the toolbar alone. **This changes
  what `4` does**: it is 2x2 now, not 4x4.
- **Each layout keeps its own geometry.** A cell may span several grid units, so
  the mixed layouts are drawn from a table of rectangles rather than a uniform
  division; the four square grids paint exactly as before. Paging, the sub/main
  stream switch and the per-camera aspect all follow the new cell count.

### The two dialogs line up

- **The add-devices window's cross moves to its title row**, where the layout
  picker's already sits - a way out for a mouse or a finger, with `BACK` left to
  the remote.
- **The layout picker holds the toolbar open while it is up**, so the button it
  was opened from does not fade away under it after the idle delay.
- **Both dialogs hand the focus back to the button they were opened from** when
  they close, whether by `BACK`, by the cross, or by choosing a layout.

## 1.4.30

Changes since 1.4.12. **A Frigate or go2rtc camera can be watched over its
WebSocket as well as its RTSP restream.** Each import captures both addresses,
the connection switch can prefer either, and `AUTO` reaches for the WebSocket
one when the RTSP port cannot be - the case of a port closed outside the LAN.

### The same stream, two ways

- **An import takes both of a camera's addresses.** Frigate and go2rtc serve
  each stream twice: the RTSP restream, and an fMP4 stream over a WebSocket
  (MSE). Both are captured now, and each carries its own login - the restream
  account for RTSP, the server's own account for the WebSocket (Frigate's
  session login, or a standalone go2rtc's `api:` one). A camera can therefore
  reach its stream whichever account and port are open.
- **The connection switch gains a WebSocket stop.** A camera with an MSE
  address cycles `AUTO`, `RTSP` and `MSE` where it used to cycle `TCP` and
  `UDP`; a camera on RTSP alone keeps the transport switch it had. The address
  shown beside it follows the choice, so a camera on MSE reads out its
  WebSocket url.
- **`AUTO` prefers RTSP and falls back to the WebSocket.** RTSP is tried first
  and, where it cannot be reached within the handshake, the MSE address is
  pulled for that attempt instead of showing a reconnect screen - which is what
  makes a camera watchable from outside the LAN, its RTSP port closed and its
  WebSocket one open.
- **The restream carries RTSP over TCP alone**, go2rtc answering every UDP
  `SETUP` with `461`. The `UDP` stop is left off a Frigate or go2rtc camera for
  that reason, and offered as before everywhere else.
- **A camera's two streams are paired over both addresses at once.** The main
  and sub streams of a Frigate or go2rtc camera are told apart by the
  resolution each measures, read now over either protocol and in parallel, so a
  closed RTSP port no longer costs a camera its sub stream; where nothing can
  be measured, a camera with more than one stream is still given a sub in the
  order the import listed them.
- **A camera carried over a WebSocket decodes on the GPU.** An MSE path had
  missed it: a plain-Baseline H.264 stream - `profile_idc` 66 with no
  constraint flag - has no entry in the hardware decoder's profile table and
  fell to the CPU. The flag is set where a stream needs it, on both paths.

### Imported cameras are held read-only until detached

- **An import's camera keeps its addresses read-only in the edit form.** The
  RTSP and MSE addresses are a pair, and hand-editing one would leave the other
  pointing at a different stream; the name stays editable, and a **Detach**
  button hands the camera over. Detaching clears the mark alone - the
  addresses, the credentials and the connection are kept, so a detached camera
  still holds the MSE address its `AUTO` falls back to.
- **The "infer sub stream" offer is drawn only where a vendor URL can match.** A
  go2rtc or Frigate restream is a stream name rather than a camera's own
  address, so the offer and its hint are left off there.

### By hand, and on the tile

- **A hand-typed camera may be a WebSocket one.** The manual entry form accepts
  any stream scheme - `rtsp`, `rtsps`, an `http(s)` MJPEG url, and now
  `ws`/`wss` - so a stream can be added without its import.
- **A tile corner can name the connection and its address.** A new on-screen
  item shows the stop the switch is on, then the masked url it pulls (`TCP
  rtsp://…`, `AUTO rtsp://…`, `MSE wss://…`), and the "all stats" corner opens
  with it. The mask is the one the settings row uses, so no password or stream
  key reaches the picture.

## 1.4.12

Changes since 1.4.6. **The system tab can leave the program and restart the
machine, and a viewer under a supervisor cannot be left by accident.**

### Exit and reboot

- **The system settings tab ends with two buttons.** *Exit* leaves the program
  at once. *Reboot* restarts the machine behind a confirmation window, and
  only where the process has the privilege to do it: `SeShutdownPrivilege` on
  Windows, the `admin` or `wheel` group on macOS, root or `systemctl` on Linux.
  Android has no reboot permission, so the button is left out there.
- **Reboot saves the configuration first**, then runs `shutdown /r /t 0`,
  `osascript … restart`, or `systemctl reboot` per platform. A failure is shown
  as a toast and the viewer stays up.

### A supervised viewer keeps the wall up

- **A supervisor marks its child with `XGVIEW_SUPERVISED=1`**, and the viewer
  reads it once at start-up. Under that mark, `Back` on the wall no longer ends
  the program — the wall is meant to stay up, and the only way out is the exit
  button in the settings. `Back` still unwinds a zoom, the discovery panel, and
  the settings themselves; only the exit path is closed.
- **The start-up toast says so.** A supervised viewer is told it is supervised
  the moment the wall comes up, the way an autostarted one already is, so the
  kiosk constraint is visible from the first frame.
- The variable rather than `--supervise` so the child cannot become a
  supervisor of itself; Android supervises itself through the activity and is
  never a supervisor's child.

## 1.4.6

Changes since 1.3.57. **H.265 is decoded now, on every platform.** A camera that
offers only HEVC no longer shows a placeholder - it is watched like any other
one, on the GPU where the machine has a decoder for it.

### H.265

- **An H.265 (HEVC) stream is ingested and decoded** on Windows, Linux, macOS
  and Android. A new RFC 7798 depacketizer rebuilds the pictures from the RTP
  the way this codec packs them, and the sets an H.265 camera advertises -
  `sprop-vps`, `sprop-sps`, `sprop-pps` - are read beside H.264's
  `sprop-parameter-sets`. The decoder is the platform's own or FFmpeg's, chosen
  as it is for H.264: the GPU where the machine offers one, the CPU otherwise.
- **Android's `AMediaCodec` is handed what it asks for**: the VPS, SPS and PPS
  as `csd-0`..`csd-2`, and the picture size read from the stream's own sequence
  parameter set. There is **no software decoder for H.265 to fall back on** -
  OpenH264 is H.264 alone - so a stream a device's own decoder will not take
  shows the placeholder, where an H.264 stream still falls back as it did.
- **The Linux package carries the H.265 hardware decoders** too, VAAPI and
  NVDEC beside H.264's, which the trimmed FFmpeg build had never been asked for.
- **A stream with B-frames is shown in order.** Every stream until now had none,
  so the decoders were opened in low latency mode; the H.265 camera has them,
  and a decoder told to be fast hands its pictures over in the order it decoded
  them - the picture played a little, jumped back, played, jumped back. The
  decoders now reorder by presentation time, which costs a few frames of latency
  on a stream that reorders and nothing at all on one that does not.
- **`Main` (8-bit) streams.** A `Main 10` stream is not decoded.

## 1.3.57

Changes since 1.3.42. **A configuration is worth carrying now.** An export is
sealed with a passphrase instead of travelling in clear, the chooser that
writes and reads it is the viewer's own rather than the desktop's, and the file
a machine keeps for itself is readable by its owner alone.

### Carrying a configuration

- **An export is sealed with a passphrase.** The whole document is encrypted -
  an [`age`](https://age-encryption.org) file, ASCII-armored, written as
  `config.age` - because the copy is what leaves the machine, and the copy is
  what someone else can find. The passphrase is asked for twice, kept nowhere,
  and importing asks for it again; a wrong one is retried where it was typed,
  with the letters visible on request. **Import still reads an older
  `config.json` in clear**, which is how a wall set up before this release moves
  over. A sealed file is not JSON, so a viewer too old to know about it refuses
  the file rather than reading it as an empty configuration.
- **The file a machine keeps for itself is readable by its owner alone**
  (`0600` on Unix, re-applied on every write). It stays in clear: the viewer
  starts at boot with nobody there to type a passphrase.
- **An import keeps what it replaces.** The previous configuration is left
  beside it as `config.json.bak` before the new one is adopted, and a JSON
  document that is not an XGView configuration is refused instead of replacing
  a wall with nothing. A checkbox still imports only the cameras, keeping the
  viewer's own settings.

### Export and import where there is no desktop

- **The chooser is the viewer's own**, drawn by egui inside the window instead
  of borrowed from the desktop. It looks and behaves the same on every desktop,
  it is driven from a remote or a keyboard as well as a mouse, and it needs no
  session to talk to: a viewer started by systemd, on a bare kiosk install with
  no `zenity` or `xdg-desktop-portal` package, used to leave a dialog that could
  not appear and a wall that could not be reached. Android keeps the system's
  document picker.
- **Back closes the chooser and nothing else.** The settings panel it was opened
  from used to close behind it on the same press; now one Back closes the
  chooser, and the panel stays. One press is also enough: the focus is handed
  over as the chooser goes up, so the viewer does not have to click or press a
  direction first.
- **The focus comes back to the button that opened it.** An import or export
  walked with a keyboard or a remote leaves the ring on the button again, the
  way editing a camera already did. A chooser opened with the mouse leaves the
  focus where it found it.
- The chooser's own labels - titles, places, buttons, its errors - are
  translated with the rest of the interface.

### The wall above the other windows

- **"Staying on top in full screen" is greyed out on XFCE**, with the note that
  the platform cannot hold a window there. `xfwm4` refuses to keep a full screen
  window above the others (`_NET_WM_STATE_ABOVE` is never applied, measured in a
  nested session and on a Debian/XFCE box), so the switch could never have done
  anything; the README said an X11 desktop like XFCE would work, which was
  wrong. Windows, macOS and other X11 window managers are unaffected.

### Android

- **An export keeps its name.** `config.age` was landing in
  `Download/xgview` as `config.age.txt`: the Downloads provider appends the
  extension the record's MIME type maps to, and `text/plain` maps to `txt`. The
  export is written with a type of its own, which maps to nothing, and the
  import picker is told about it so the viewer's own exports stay selectable.

### Internals

- The export and import choosers no longer go through `rfd`, and neither do the
  thread, the session bus check and the window-level suspension that were there
  to stop a dialog from holding up the wall. The chooser is an egui library
  pinned to the egui version it was built against (`0.11` against `0.32`), so
  egui moves first when either is upgraded.
- The README's get started and get the build sections name macOS, which the
  1.3.37 notes had left out.

## 1.3.42

Changes since 1.3.37. **Android decodes H.264 on the CPU when the platform's own
decoder will not take the stream**, so a camera it would have refused is watched
rather than left dark.

### Android

- **H.264 falls back to OpenH264.** `AMediaCodec` was the only decoder the
  Android build carried, and it does not take every stream a camera offers - a
  profile its decoders do not implement, or a device already holding as many
  hardware sessions as it allows - which left the tile dark with nothing else to
  try. The platform's decoder is still tried first; one that refuses hands the
  access unit it refused, which is the one carrying the parameter sets, to the
  software decoder, and that tile then reads `SW`. Confirmed on a SHIELD: nine
  channels, every one decoding, no errors either way.
- **The decoding setting stays greyed out there.** The software path covers H.264
  alone, so preferring the CPU would leave H.265 on the platform's decoder
  whatever the setting said. What the setting was for - a stream the platform
  will not take - the fallback answers on its own.
- **The APK carries its C++ runtime.** OpenH264 is C++, and Android keeps the C++
  runtime in the platform rather than handing one to a library of ours, so
  `libc++_shared.so` travels beside it. The APK goes from 13.1 MB to 15.2 MB.

### Internals

- The line beside the decoding setting describes what a platform with a fallback
  of its own does; a build with no hardware decoder at all takes the CPU-only
  wording instead.

## 1.3.37

Changes since 1.3.24. **macOS becomes a supported platform** - it builds, decodes
on the GPU, starts on boot, and ships as a signed app that runs on Intel and on
Apple silicon alike.

### macOS

- **The viewer builds and runs on macOS.** Most of the work was what an ABI
  decides rather than what the viewer does: `va_list` is a plain pointer on
  Apple's AArch64 and a tag structure on the System V one, and a build for an
  architecture other than the one it is running on has to be allowed to ask
  pkg-config about it.
- **It decodes on the GPU through VideoToolbox.** That is the platform's own
  decoder, so there is nothing to install; a stream it will not take falls back
  to the software path, the way the other platforms' devices do.
- **Start on boot writes a LaunchAgent** at
  `~/Library/LaunchAgents/com.xhbl.xgview.plist`, which `launchd` reads at the
  next logon, and it is supervised like every other platform's entry. The switch
  used to write an XDG `.desktop` file, which nothing on macOS reads.
- **`scripts/build-macos.sh` produces a `.app`.** The FFmpeg libraries it links
  are copied into `Contents/Frameworks` and every reference to them rewritten to
  `@rpath`, so the bundle carries its own decoder; the language packs travel in
  `Contents/Resources`; and the bundle is signed ad-hoc, inside out. Both
  architectures are built and joined with `lipo`, so one download runs on either
  Mac. Handing it to anyone over the network still needs a Developer ID
  certificate and notarisation, which the script does not do.

### Internals

- The package carries two binaries, which had made `cargo run` ambiguous: the
  viewer is now the manifest's `default-run`, and the console entry point beside
  it is reached by name.
- The test for Simplified against Traditional Chinese was computed on every
  platform while only Windows, Linux and Android read it, which warned on macOS.

## 1.3.24

Changes since 1.3.18. The wall keeps itself up, can be held above the other
windows, and can be limited to one window per configuration.

### Keeping the wall up

- **`--supervise` starts the viewer again when it dies.** A kiosk machine has
  nobody watching it, so a viewer that comes up at boot and dies an hour later
  has not been started at all. The switch makes the process a supervisor: it
  starts the viewer, waits, and starts it again when it dies without having been
  asked to stop - three times within ten minutes, and then it leaves it down. A
  viewer that was asked to stop, or that cannot draw on the machine at all,
  exits with a code that says so and is not started again.
- **The start-on-boot entry now asks to be supervised**, so a machine that boots
  into the wall stays that way on its own. Windows' scheduled task is the one
  mechanism left out, having a failure restart of its own.
- **The desktop is asked to leave the screen alone.** Keeping the machine awake
  was already there, but a desktop like XFCE blanks the screen on a timer of its
  own - X11's DPMS - which logind's inhibitor never reaches, so the screen went
  dark with the switch on. The services that own the screen, the screensaver
  daemon and the power manager, are now asked over the session bus as well, and
  the two are held together.

### One window per configuration

- **A second launch brings the wall forward instead of opening a second one.**
  The lock is the configuration file's, named after it and kept beside it, so a
  wall deliberately run from another `--config` still opens. It is a bound
  socket on Unix and a pair of named kernel objects on Windows; a Wayland
  session cannot bring the window forward, so a second launch there ends
  quietly. Android takes no lock - its activity is `singleTask`.

### The wall above the others

- **A full-screen wall can be held on top**, so a panel, a notification or
  another window cannot cover the cameras. A Display tab option, off unless
  asked for, and only in full screen. Windows, macOS and X11 can honour it; a
  Wayland session cannot and the switch is greyed out there.
- The wall is taken off the top around what the viewer opens that has to come up
  in front of it: a file dialog for export or import, and the browser a link
  opens.

### Display

- **A tile's corner names the codec instead of the transport**: `H264 200kbps`
  where it read `TCP 200kbps`. The codec is what the stream announces in its own
  description, and the corner item's settings button now says "Codec + rate".

## 1.3.18

Changes since 1.3.16. The Linux package decodes on the GPU.

### Hardware decoding

- **The Linux package carries a hardware decoder now.** The FFmpeg it builds had
  been left with software decoding alone, so every tile showed `SW` on every
  machine - an NVIDIA card under WSL, an Intel iGPU on a desktop - however
  capable the hardware was. The VAAPI and NVDEC hwaccels for H.264 (the one codec
  the pipeline asks a device for) are now compiled in, and `vaapi` on Intel and
  AMD and `cuda` on NVIDIA both open where the machine offers them.
- **VAAPI's libva travels in the package.** It is linked rather than opened at
  run time, so libva is built from source at package time and staged beside the
  executable with `libva-drm`: a machine that never installed libva can still
  decode on the GPU. The bundled copy has the VA driver directories compiled in,
  because the driver itself is the machine's own and it has to be told where that
  machine keeps it.
- **The CUDA side ships no library.** `nv-codec-headers` is headers only and the
  driver is opened at run time, so nothing NVIDIA-specific is in the package; a
  machine without the driver simply falls through to the next device, or the CPU.

## 1.3.16

Changes since 1.3.7. The wall holds camera groups it switches between, and a few
controls were cleared up.

### Groups

- **Camera groups, switched from the settings.** Each group is its own set of
  cameras with its own grid layout and paging, so a two-camera view and a
  nine-camera one need no re-arranging to move between. They are a strip of tabs
  at the top of the *Cameras* settings page, each showing its name and the number
  of cameras it holds, with the button that adds one at the end. A new group goes
  on the wall at once, named "New Group", with the focus in its name field; the
  built-in first group is always there and cannot be removed, and removing
  another takes its cameras with it. Any group can be made the default, which
  swaps it into the built-in slot and leaves it on the wall.
- **The groups are not deduplicated against each other.** The same camera may be
  an entry in more than one, added and removed independently - an import into a
  group only ever matches an entry of that group - and reordering likewise moves
  only the group being looked at.
- Which group is on the wall is named in the status bar, on an empty wall and in
  the dialogs that add and edit cameras - and left out of all of them when the
  built-in group is the only one there is.
- **Each group keeps its view.** The layout, the page and the focused tile are
  held per group and restored when it is switched to.
- `--print-schedule` prints every group in turn, each with its name, camera
  counts and grid.

### Controls

- A camera that carries a sub stream is marked `w/sub` rather than `sub`, which
  read as though the row *was* the sub stream.
- The add-devices window closes with a cross rather than the word "Close".
- The discovery summary under *Add devices* is gone, and the blackout switch
  carries its own label instead of a bare box under a heading.

### Internals

- A camera entry records the group it belongs to, and the configuration holds the
  groups' names and views. A `config.json` written before groups has its layout
  folded into the first group rather than reset.

## 1.3.7

Changes since 1.2.107. Almost all of it the *add devices* window: two more
sources to import cameras from, and the details of the restream read from the
server rather than assumed.

### Import

- **Frigate and go2rtc, as two tabs of their own.** A wall that already has an
  aggregator in front of its cameras - Frigate (which embeds go2rtc) or a
  standalone go2rtc - can point XGView at it and import every camera it
  publishes, instead of re-adding each one. Frigate is read through its own API
  alone (`POST /api/login` for a JWT, then `/api/config`): it groups each camera
  with the go2rtc streams behind it, and pairs main and sub by **measured**
  resolution - never by Frigate's `detect` / `record` roles, which name a
  purpose and let a viewer record the sub feed to save space. go2rtc carries no
  grouping, so its tab is a flat list, one camera per stream. Neither tab
  depends on the other.
- **The "Synology NAS" tab is now "Synology SS".** It signs in to Surveillance
  Station, which is the program and not the NAS it runs on, so the wording that
  called it "the NAS" now says Surveillance Station.
- **The restream port and account are read from the server, not assumed.** Both
  were hard-coded to 8554. The port now comes from go2rtc's `rtsp.listen`
  (through `/api`) or from a Frigate input path, with 8554 only the last resort;
  the account is read where the server names one - Frigate's `/api/config`
  carries `go2rtc.rtsp` in clear, and go2rtc serves its own configuration file
  at `/api/config`, whose `rtsp:` block names the account its `/api` hides by
  design. Either can still be typed on the tab.
- **A missing restream account is said out loud.** When none can be read and the
  field is left empty, the go2rtc tab says so in place of its "leave empty" hint:
  a protected restream would otherwise fail with a 401 once the camera was added,
  with nothing to say why.
- Every tab now lays its accounts out the same way, and a status belongs to the
  tab that reported it. A failed request carries the `reqwest` source chain, so
  "error sending request for url (…)" is followed by the cause under it.

## 1.2.107

Changes since 1.2.98. 1.2.105 was built without an entry of its own, so its
changes are folded in here.

### Android

- **The viewer opens full screen in one step.** Full screen is asked for on the
  viewport builder, so the window is the screen before it is ever seen, rather
  than being shown at its window size and opening out a moment later.
- **Either landscape direction is allowed.** The activity is pinned to
  `userLandscape`, so a box mounted the other way round - or turned through 180
  degrees - no longer keeps an upside-down wall.
- **The wall keeps clear of the navigation bar wherever it is.** The strip is
  read on all four edges rather than the two horizontal ones, so a phone (strip
  along a short edge) and a tablet (along the bottom) both leave it free.

### Windows

- **The command line lives in `xgview.com`, installed beside `xgview.exe`.** A
  shell finds the `.com` first and, being a console application, waits for it -
  so `xgview --print-schedule` prints, `--install-autostart` reports a non-zero
  exit code, and a bare `xgview` shows the log in the console it was started
  from. `xgview.exe` takes the same switches and is what a shortcut and the
  start-on-boot entry run.

### Playback

- **The video is framed from the interleaved channel the server confirms, not
  the one requested.** A `SETUP` answer may name its own `interleaved=RTP-RTCP`
  pair; go2rtc numbers channels by track index, so a stream whose SDP lists
  audio first puts the video on `2-3` whatever was asked for. The client read
  channel 2 as RTCP and discarded the picture, and such a tile stayed on
  `connecting` for good. The requested pair is now only a suggestion.

### Discovery

- **A camera that names no sub stream still has one.** When no ONVIF profile
  names itself like a sub stream, the smallest genuinely *smaller* profile is
  used for the sub stream rather than the URL being guessed - so a FOSCAM's
  `prof0` / `prof1` gets a real `…/videoSub` from `GetStreamUri`.
- The sub-stream badge now says where an address came from, not what it looks
  like: a sub stream an ONVIF profile produced is no longer reported as
  "derived" merely because it reads like the `/videoMain` -> `/videoSub` rule's
  answer.

### Build

- **Linux is packaged in a container** (rockylinux:8), which lowers the glibc
  floor from the build host's 2.39 to **2.28**, and every platform's package is
  named one way: `xgview-<version>-<os>-<arch>.<ext>`. The Linux package ships
  its own `install.sh`.
- The docs note the APK is arm64-v8a only, and the 32-bit build examples are
  gone.

## 1.2.98

Changes since 1.2.95. Almost all of it Android, and most of that one class of
device: a box whose Vulkan driver is older than 1.1 (Adreno on Android 8.x,
Vulkan 1.0), which enumerates an adapter, hands out a device, and then loses it
while the first frame is being built.

### Android

- **Such a device now comes up on its first launch.** The Vulkan version is read
  from `PackageManager` before the renderer is built, and a device below 1.1 is
  sent to the OpenGL ES backend instead of being allowed to fail. Before this,
  the first launch died of `SIGABRT` and only the second one drew anything.
- **A launch that fails anyway is caught and recovered.** The renderer's panic is
  caught, written to logcat, and the app brings itself back on GL a few seconds
  later - no remote needed. A panic later in a run restarts the viewer on the
  backend that had plainly been working, and leaves the fallback markers alone.
- **Restarts are bounded**: three within ten minutes, after which the viewer is
  left closed. A device that can draw on neither backend no longer restarts
  itself for ever.
- **The fallback markers expire** when the app version or the device's
  `Build.FINGERPRINT` changes, so a driver fixed by an OTA is tried again.
- For support: a `force-vulkan` file in the app's external data directory forces
  the Vulkan path on a device the version gate would keep off it, and says so in
  its log.

### Build

- **Fixed: an Android build could package a stale ABI.** A library left in
  `android-build/jniLibs` by an earlier build for another ABI was merged into the
  APK even though the file name mentioned only the ABIs of that run.
  `xgview-1.2.98-arm64-v8a.apk` had grown to 21.8 MB that way - 8.9 MB of it a
  32-bit library older than every fix above. Both build scripts now empty the
  output tree first, and the APK is 12.9 MB again.

### Internals

- The backend decision is a pure function in `monitor_gui::backend`, with
  table-driven tests that run on the host rather than only on a device.
- No `std::env::set_var` is left in the process: the GL backend is requested
  through egui-wgpu's setup, and the Android configuration directory is handed
  to `monitor_core` as an argument.
