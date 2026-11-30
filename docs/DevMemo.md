# DevMemo

Development notes: camera quirks, decoding pitfalls, and the diagnostics that
found them. Everything here was observed on real hardware and the numbers are
measurements, not estimates.

---

## 1. An access unit can arrive inside a single FU-A sequence

*FOSCAM MCS2020, both `/videoSub` and `/videoMain` — 2026-09-30*

**Symptom.** The channel showed a slideshow: the picture advanced roughly once
every two seconds and the burned in timecode jumped. The stream window read
`units=1-2  dropped≈30` per two seconds while `fps` sat at a healthy 25.

**Ruled out, and how:**

| Question | Answer |
| --- | --- |
| Are packets being lost? | No. The RTP sequence numbers ran consecutively over 250 packets, zero gaps and zero missing. |
| Is the camera serving us a degraded stream? | No. `ffmpeg` against the same URL pulls the same order of bitrate (2.3 Mbps) and decodes 143 frames in 5.7 s. |
| Is it the session setup? | No. Matching the `PLAY`/`Content-Base` URI, setting up the audio track, the user agent, the preemptive `Authorization` header and RTCP receiver reports each changed nothing. |

**The cause.** The camera packs a *whole access unit* into one FU-A sequence.
The fragment header names only the leading NAL, an `SEI`; the slices follow
inside the same payload, behind Annex-B start codes:

```
[0x06 SEI (47 bytes)] [00 00 01][slice] [00 00 01][slice]
```

Reassembling one such unit and dumping it made the shape plain:

```
unit: size=11428  firstType=6  startCodes=2  types=[1,1]  firstStartCodeAt=48
```

`H264Depacketizer::append_nal` inspected only the first byte, so every picture
looked like a bare parameter set: `frame_has_slice` stayed false and `finish`
threw the picture away. Key frames survived because their blob happens to open
with an IDR.

`ffmpeg` is unaffected because it runs the H.264 **parser** over the
depacketized buffer, and the parser splits it on those start codes.

**The rule.** A payload is not necessarily one NAL unit. Split it on start codes
and classify every unit it carries. Slicing on start codes is safe inside a
coded picture: H.264 inserts emulation prevention bytes precisely so the
sequence cannot occur in slice data.

Implemented by `split_nal_units` + `H264Depacketizer::classify` in
`crates/monitor_core/src/h264.rs`, locked by the regression test
`picks_the_slices_out_of_an_access_unit_packed_into_one_fragment_sequence`.

**After the fix**, on the same hardware:

| | before | after |
| --- | --- | --- |
| sub stream | `units=0-1  dropped≈30` | `units=30  dropped=0` |
| main stream | `units=1-2  dropped≈50` | `units=50  dropped=0` |

`units` now tracks `fps` exactly on every channel.

---

## 2. Diagnostics that paid off

**Never conclude "the camera is at fault" from our own counters alone.** The
episode above cost a long detour because a slice-less stream *looked* like a
property of the camera. Run a reference client against the same URL and compare
before blaming the device.

Three checks settled it, in this order:

1. **RTP sequence numbers.** Consecutive numbers mean nothing was lost in
   transit and the sender really is not producing the packets. Gaps mean the
   client is dropping them. This one fact splits the problem in half.
2. **A reference client.**
   `ffmpeg -rtsp_transport tcp -i <url> -t 10 -c copy -f h264 dump.h264`, then
   tally the NAL types in `dump.h264`. If the reference decodes pictures and we
   do not, the difference is in our code or our session — not the camera.
3. **The raw bytes.** Dumping the first few RTP payloads and reading them in hex
   beats any amount of theorising. A repeated four byte prefix that first looked
   like corruption turned out to be nothing more than a static scene.

`ffprobe -hide_banner -rtsp_transport tcp -i <url>` is worth running first: it
prints the codec, profile, pixel format and resolution the decoder will see.

**Check what your own log forwarding drops.** Every libavcodec message goes
through one callback, and mapping its `AV_LOG_ERROR` down to `debug` is enough
to hide the only line that names a hardware-decoder refusal: a `WARN | ERROR`
grep comes back empty, and the search moves on to the wrong suspect. Ours did
exactly that for a whole afternoon.

Keep a per session trace of the first N packets behind a counter while chasing
something like this, then delete it. The traces in `pipeline/rtsp_session.rs`
that name the interleaved channel, the NAL type, the marker bit and the RTP
timestamp found this bug; they are noise once the session is understood.

---

## 3. Camera quirks seen so far

| Camera | Quirk |
| --- | --- |
| FOSCAM MCS2020, C2 | `Content-Base` names a *different port* than the one asked for (`…:65534/videoSub/` against `:88`). `PLAY` has to target the announced aggregate URL, as RFC 2326 §10.6 requires. |
| FOSCAM MCS2020 | The SDP carries no `a=fmtp` / `sprop-parameter-sets`, so the parameter sets have to be cached from the stream and injected by hand. |
| FOSCAM MCS2020 | An `SEI` precedes every picture, and one FU-A sequence carries the whole access unit — see §1. |
| Reolink doorbell | Requires HTTP Digest and answers `401` to the first `DESCRIBE`. |
| Several | Set the RTP marker bit on the packets carrying parameter sets rather than on the last slice, so pictures also have to be closed by a change of RTP timestamp. |
| FOSCAM R2 V4 | Sends around thirty pictures before its first `IDR`. A decoder rejects every one of them for want of a reference frame, so the first second of a session is a burst of failures that clears itself — see §4 for what that does to libavcodec's output. |
| Reolink doorbell | Does not really serve four concurrent sessions. With four open the stream degrades to a picture every six to eight seconds where it runs at fifteen, and the fourth suffers first. Nothing is refused and nothing is reported — see §8. |
| FOSCAM MCS2021, and one unbranded `IP-Camera` | Declare the Baseline profile *without* `constraint_set1_flag`, a declaration the Direct3D 11 decoder has no mode for. Both streams of both cameras decode on the CPU until the flag is set for them — see §7. |
| FOSCAM (北过道, `192.168.27.42`) | Answers the ONVIF Profile T probe with an `a=sendonly` `audioback` media (`PCMU/8000`) and accepts the talk-back `SETUP` and 150 written packets, but nothing comes out of its speaker — direct and through go2rtc alike. The media is advertised; the hardware does not play it. The vendor's own two-way audio is probably its HTTP path rather than this one, so a back channel that answers is not proof of a speaker that works. |

---

## 4. The FFmpeg decoder backend

**Building.** `ffmpeg-next` binds through `ffmpeg-sys-next`, which runs
`bindgen` at build time. That needs two things:

- the FFmpeg development libraries, found through `VCPKG_ROOT`
  (`vcpkg install ffmpeg:x64-windows`);
- **libclang**, for bindgen — `winget install LLVM.LLVM`, then
  `setx LIBCLANG_PATH "C:\Program Files\LLVM\bin"`.

Visual Studio's `VC\Tools\Llvm` may hold only `clang-format.exe` and
`clang-tidy.exe`; the component that brings `libclang.dll` is *C++ Clang
Compiler for Windows*.

`ffmpeg-sys-next` has its own vcpkg code path, so `VCPKG_ROOT` is enough and
`FFMPEG_DIR` is not needed.

**Runtime.** The sys crate copies the DLLs into its own build directory, not
next to the executable, so the FFmpeg `bin` directory has to be on `PATH` — or
the DLLs copied beside the shipped binary.

**Low latency.** The wrapper's defaults hold pictures back for frame threading
and for reordering. Open the decoder with `AV_CODEC_FLAG_LOW_DELAY`,
`thread_count = 1` and `thread_type = 0`, otherwise a live view carries a delay
of several frames.

**Version pairing.** `ffmpeg-next`'s major version tracks the FFmpeg release it
binds to (9 ↔ `avcodec-63`), but the crate is not tied to that one release: it
carries version branches from 5.1 up. The same source therefore builds against
vcpkg's 9.0.2 on Windows and against Ubuntu 24.04's 6.1 on Linux. Worth checking
before spending a build of FFmpeg from source to match.

**Building on Linux.** The libraries come from the distribution:
`libavcodec-dev`, `libavformat-dev`, `libavutil-dev`, `libswscale-dev`,
`libswresample-dev`, and `libavfilter-dev` together with `libavdevice-dev` for
the features the crate enables by default. A missing one stops the build naming
the `.pc` file it went looking for, which is the whole diagnosis.

**Packaging for Linux.** A distribution's FFmpeg is linked against the whole
world - x264, x265, dav1d, rav1e, libplacebo, librsvg - so `ldd` on a binary
built against it names close to two hundred libraries, none of which a machine
that never installed them can load, and some of which (`libGL`, `libvulkan`,
`libX11`) must not travel in a package at all. `scripts/build-linux.sh` builds
its own trimmed FFmpeg instead - the decoders the pipeline asks for, and no
third party dependency - and stages it with the executable, which finds the
seven shared libraries beside it through an `$ORIGIN` rpath:
`target/xgview-<version>-linux-x86_64.tar.gz` unpacks and runs. The FFmpeg
release is pinned by `FFMPEG_VERSION` (8.0.3, so `avcodec-62`; Windows' vcpkg
builds `avcodec-63` - the crate carries a branch for each). The trim costs one
thing, visible in the script: the x86 SIMD paths need `nasm` on the build
machine. Hardware decoding is compiled in - `--enable-vaapi --enable-ffnvcodec
--enable-nvdec`, the VAAPI and NVDEC hwaccels for H.264 - and it adds two build
inputs of its own. `nv-codec-headers` is headers only: FFmpeg reaches CUDA
through its dynlink shims, so libcuda and libnvcuvid are opened at run time and
nothing NVIDIA-specific travels in the package. `libva` is the other way round:
VAAPI is *linked*, so libva 2.22.0 is built from source and staged beside the
executable with `libva-drm`, or the program would not start on a machine that
never installed it. The bundled libva has the VA driver directories compiled in
(`XGVIEW_VA_DRIVER_DIRS`), because the driver is the machine's own and this
libva has to be told where that machine keeps it.

The glibc floor is the build machine's, which is what `--docker` is for: a
release is built by running the same script inside a `rockylinux:8` container,
whose 2.28 lets the package run from Ubuntu 20.04 / Debian 10 / RHEL 8 on,
where a build on an Ubuntu 24.04 host asks for 2.39. The container's toolchain
is baked into an image (`scripts/Dockerfile.linux-build`) and its working tree
is kept in a docker volume, so only the first run pays for either. Every build
ends by printing the floor it measured.

The package also carries its icons and an `install.sh`. Running it puts the
bundle in `~/.local/opt/xgview` (or `/opt/xgview` with `sudo ./install.sh
--system`), the icons into the hicolor theme and a desktop entry into the
application grid, with a symlink on `PATH` beside them; `--uninstall` takes the
same four things back out and leaves the configuration in `~/.config/xgview`
alone. The folder stays whole because the `$ORIGIN` rpath is what finds the
libraries - there is no `bin/` and `lib/` split to install into, which is why
`/opt` is the shape it fits.

**Building on Android.** FFmpeg is not built there and the manifest says so: it
is declared for targets other than Android, so enabling the crate's default
features pulls none of it into the Android dependency graph. OpenH264 *is* built,
as the fallback for an H.264 stream `AMediaCodec` will not take: the platform
decoder is tried first, and a refusal at open time hands the access unit that was
refused to the software one (`monitor_codec::fallback`). It is C++, so `cc` links
a C++ runtime - Android's shared one, `libc++_shared`, which the build scripts
take from the NDK and put in the APK beside the library that needs it. The static
runtime is the tidier-looking alternative and a trap: Android keeps it in two
archives, and `CXXSTDLIB=c++_static` alone leaves the library loading with its
RTTI undefined ("cannot locate symbol `_ZTVN10__cxxabiv117__class_type_infoE`",
on the device, at launch).

**libavcodec logs to `stderr` on its own.** It writes there directly unless it is
given a callback, with no timestamp, no target and no filter that can reach it,
and it reports at error level what a live camera produces routinely. The camera
in §3 is the example: thirty pictures rejected for want of a reference frame,
six lines each, which is nearly two hundred unformatted lines for one camera in
one session. The backend installs `av_log_set_callback` and hands the messages to
`tracing` at debug level instead, which leaves the console the one line that says
what is going on — the pipeline's own warning — and brings the detail back under
`RUST_LOG=xgview=debug`.

That callback is the one place where the platforms differ in a *type* rather than
in a value: a `va_list` is a plain pointer on Windows and a pointer to
`__va_list_tag` on Linux, so its signature is spelled once per platform behind an
alias.

---

## 5. H.264 parameter sets and decoder state

**A picture must carry both halves of the pair.** A decoder rejects an access
unit that holds only an SPS or only a PPS. Cache the sets keyed by *kind and
id*, newest copy wins, and inject the cached pair in front of every picture that
does not carry both halves itself.

Keeping every distinct set keyed by content instead lets two SPS with the same
id into the cache. The decoder then ends the access unit it is reading and
starts a new sequence, which costs far more than it saves.

**Software decoders latch on error.** Cisco OpenH264 opened with
`ERROR_CON_DISABLE` raises its internal "parameter sets lost" flag after any
decode failure, and from then on discards *every* picture without an IDR until
the next key frame — and each dropped picture raises the flag again, so it never
recovers. The symptom is a stream that only ever shows key frames while the
console fills with `Native:16` (`dsNoParamSets`) and `Native:18`. Passing
`ERROR_CON_SLICE_COPY_CROSS_IDR_FREEZE_RES_CHANGE` to the raw API fixes it, and
the concealed pictures then have to be taken straight from the raw decoder
because the wrapper discards frames reported with an error state.

**An access unit that holds no slice is not a picture.** Cameras send SPS and
PPS as marker terminated units of their own; handing those to the decoder earns
a `dsNoParamSets` error. Filter them out, but remember the sets first.

---

## 6. Putting a picture on screen: NV12 planes and egui's texture convention

**Both backends hand over NV12.** OpenH264 is reordered from I420 and FFmpeg
scales to `Pixel::NV12`, so the frame crossing into the UI carries luma and one
interleaved chroma plane. Uploading those two planes costs 1.5 bytes per pixel
against 4 for RGBA, and the colour matrix moves into a fragment shader, where it
used to be spent on the CPU once per pixel per channel per frame.

**wgpu demands 256 byte rows.** `bytes_per_row` of a `write_texture` must be a
multiple of 256, and a 1920 wide luma row is not. Both planes are copied into a
padded scratch buffer first. They can share one row length: a chroma pair covers
two luma samples, so a row of interleaved U and V bytes is as long as a luma row.

**egui takes a sampled texture for a gamma value.** Its shader says so itself:

```wgsl
// We expect "normal" textures that are NOT sRGB-aware.
let tex_gamma = textureSample(r_tex_color, r_tex_sampler, in.tex_coord);
```

That one comment is the whole rule. The texture handed to
`register_native_texture` must **not** use an sRGB format, and the shader must
write the BT.601 result out as it is — no `srgb_to_linear`, no other gamma
compensation. An sRGB format makes the hardware decode on sample, on top of the
decode egui's own shader does for a linear framebuffer, and the picture lands one
gamma step too dark.

The mistake is worth recording because the wrong reasoning is convincing: an
sRGB render target *does* encode what is written to it, so compensating for that
looks correct in isolation. What it misses is that egui decodes again on the way
in, and the two do not cancel unless the format is non-sRGB. The symptom was
unmistakable the moment the two windows were put side by side — mid grey came out
at 55 instead of 128 — and neither the counters (`units == decoded`, `errors=0`)
nor the wgpu validation layer said a word.

`crates/monitor_gui/src/video.rs` holds all of it.

---

## 7. Decoding on the GPU

**One shape, several devices.** Asking libavcodec to decode on the GPU is three
steps wherever it runs:

```text
av_hwdevice_ctx_create    ->  hw_device_ctx
get_format callback       ->  the pixel format that device produces
av_hwframe_transfer_data  ->  the picture back in system memory, as NV12
```

Only two values change between devices: the `AVHWDeviceType` and the matching
`AVPixelFormat`. That is the whole argument for keeping the hardware path inside
the FFmpeg backend rather than beside it, one copy per operating system.
`crates/monitor_codec/src/ffmpeg.rs` holds the steps once and a table of devices,
a `Device` each: the type, its format in both vocabularies, and the name it
reports. `prefer_hardware`, the negotiation callback, needs no state - a decoder
only offers the formats of the device it was given, so whichever entry of the
table appears in the list is the one to take.

**The devices, best first.** They are tried in order and the first that opens is
used; a machine with none of them falls through to the CPU.

| Platform | Order | Why |
| --- | --- | --- |
| Linux | `cuda`, `vaapi` | The NVIDIA driver does not implement VAAPI. Reaching it takes a bridging package, so on an NVIDIA machine VAAPI is the second hand path. |
| Windows | `d3d11va`, `cuda` | Direct3D 11 serves every vendor including NVIDIA, drives the same decoding hardware, and asks for nothing beyond the graphics driver. CUDA has nothing to win in front of it. |
| macOS | `videotoolbox` | One entry, and nothing to order: it is part of the system, so there is no driver to look for and no second path behind it. |

A device that turns us down is logged at `debug` and the next is tried; only the
whole table failing is a `warn`. A machine with one device out of two is not a
problem to report - it is the reason for the table.

**Requested is not in use.** Two facts are kept apart, and it is worth keeping
them apart: the `Device` the decoder was handed is what `name()` reports, while
`hardware` is set only when a picture arrives back in that device's pixel format.
Accepting the device is the decoder's decision, and the first picture is where it
shows. The grid shows `hardware`.

**What it is worth, measured.** Four 640x480 sub streams:

| | hardware | software |
| --- | --- | --- |
| Windows, Direct3D 11 | 2-3 ms per picture | 4-5 ms |
| WSL, CUDA | 10-15 ms | 4-19 ms |

The Windows row is the point of the feature: on a native GPU path the decoding
really does leave the CPU. The WSL row is a warning about the environment, not
about the code - see below. The first pictures of a session cost 100-300 ms while
the CUDA context comes up, and FFmpeg reuses the process-wide primary CUDA
context, so a grid of channels shares one rather than creating a context each.

### Hardware decoding under WSL, and what it can and cannot tell you

WSL2 has no `/dev/dri`, so the DRM render node VAAPI needs is simply not there.
`LIBVA_DRIVER_NAME=d3d12 vainfo` prints the libva version and exits: Mesa does
ship `d3d12_drv_video.so`, so the driver is present, but it is the *display* that
cannot be opened, and there is no way round that from inside the distribution.

What WSL2 does have is `/dev/dxg`, and the NVIDIA driver for it brings
`libnvcuvid.so`, `libnvidia-encode.so` and `libcuda.so`. With those on the linker
path and a libavutil built with the CUDA hwcontext, `cuda` opens and decodes for
real. Two checks before believing it: `nvidia-smi -L` answering, and
`strings libavutil.so | grep libcuda.so.1` finding the loader.

`h264_cuvid` living in libavcodec is not the same fact. That is a decoder in its
own right; `cuda` is the hwaccel, and a build can carry either without the other.

**Do not benchmark hardware decoding in WSL.** The GPU is reached through
`/dev/dxg` and a paravirtualised driver stack, so the copy back into system
memory - the step no hardware decoder in this design avoids - costs far more than
it does natively. On a stream small enough that the CPU decoder was never the
bottleneck, the result is a hardware path that measures no faster than the
software one and sometimes slower. Use the environment to prove the path opens,
the fallback is reached when it does not, and the pictures are right. Take the
numbers from the machine the program will actually run on.

### A stream the hardware decoder will not take

Nine channels on an N5105: seven decoded on the GPU and two on the CPU, with
nothing about the two pictures to say why. The trail, because it is the one to
walk again:

1. **Not a device limit.** Nine `av_hwdevice_ctx_create` calls, nine successes;
   `no device for the hardware decoder` never logged, every decoder configured.
   Whatever was happening was inside libavcodec, not at our `open_device`.
2. **Not concurrency.** One of the two channels run alone in an otherwise empty
   grid still came up on the CPU, and so did both its streams. A limit on
   concurrent sessions would have cleared.
3. **Not the fields a decoder screens.** Read out of the sequence parameter
   set: profile, level, chroma, bit depth, frame_num period, POC type,
   reference count, VUI. A working camera matched a failing one on all of them
   but `pic_order_cnt_type` - and a second working camera shared that too.
4. **The bytes.** The two sets differed in their third byte, the constraint
   flags, and that was the whole of it.

`ff_h264_get_profile` (`libavcodec/h264_parse.c`) reads `profile_idc` 66 as
`CONSTRAINED_BASELINE` **only when `constraint_set1_flag` is set**; without it
the stream is plain `BASELINE`. And the Direct3D 11 / DXVA mode table
(`libavcodec/dxva2.c`, `prof_h264_high[]`) matches three profiles and no more:
`CONSTRAINED_BASELINE`, `MAIN`, `HIGH`. So a camera declaring plain Baseline
finds no mode at all, `dxva_get_decoder_guid` fails, the hwaccel initialisation
fails, and libavcodec falls back to the software decoder - reporting it at
*error* level as `Failed setup for format d3d11: hwaccel initialisation returned
error`, which our log forwarding was dropping to `debug` (see §2).

**What we do about it.** `monitor_codec::sps::constrain_baseline` sets that one
bit in the sequence parameter sets handed to the decoder, decided once per
session from the first parameter set the stream carries and applied to every
access unit after it. The flag declares that the stream obeys the constraints of
the Main profile - no arbitrary slice order, no flexible macroblock ordering, no
redundant slices - which is true of every stream here and is what the camera
should have said itself. The pictures are untouched. A stream that did use those
features could not be hardware decoded whatever the flag says, which is why they
are not in the mode list to begin with; and the healthy majority of channels is
never touched at all. The change is announced at `info`, because decoding from
bytes the camera did not send is not something to do quietly.

**Two facts about where the failure lands.** The profile comes from the
*stream*, not from the configuration, and `ff_get_format` runs after the
sequence parameter set is parsed (`h264_slice.c`) - so nothing the SDP says, a
size or a profile or a hint, has any bearing on whether the hardware path is
taken. When a channel decodes on the CPU for no visible reason, run with
`RUST_LOG=xgview::pipeline=debug,xgview::codec=debug` and read the `stream
parameter set` line first.

---

## 8. What a full grid costs

Sixteen channels — four cameras pulled four times each, 640x480 sub streams,
hardware decoding — measured over a minute of steady state:

| | |
| --- | --- |
| CPU | 0.67 of a core |
| Working set | 725 MB |
| Threads | 391 |
| Per picture | 1-4 ms to decode and hand it over |
| Decode failures, units dropped | none, beyond the session-start burst of §3 |

This side is not what runs out first; the cameras are. The doorbell of §3 does
not really serve four sessions at once, which is why a grid built from a few
cameras repeated tests the cameras rather than the wall. Sixteen *different*
cameras would put the same load here.

**A session can go quiet without going away**, which is the failure the run was
worth having. Timing a session by its packets only catches a stream that stops
entirely; the doorbell kept talking, at one access unit every few seconds, so
every counter looked calm while the tile had stopped moving. The pipeline now
times a session by its *pictures*, and the deadline it allows is learned from the
stream rather than fixed: twice the shortest interval between two of its key
frames, floored at five seconds and capped at fifteen, with a longer floor before
the first picture arrives. Measured afterwards on the same four-by-four: four
verdicts, one per instance of the doorbell, and none on the other twelve
channels.

Learned rather than set, because the only legitimate reason for a long gap
between pictures is a wait for the next key frame, and a group of pictures is one
second on one camera and ten on another. It is the *shortest* interval that is
kept, never the most recent one: an estimate that followed the stream's recent
behaviour would be fed by the very condition the deadline exists to detect, and a
stream that had begun to dribble would widen its own deadline until it never
fired. On the cameras to hand it reads five seconds for three of them and six for
the MCS2020, whose group is three seconds - the camera that a fixed five second
deadline was quietly cutting off whenever it waited for a key frame.

---

## 9. Android: the `AMediaCodec` path, and a vendor abort that blocks it

Measured on a SHIELD Android TV (Android 11), against the same eight cameras.
Everything below was found by running on the device; the Android target had
never been built before, so the build chain came first.

**The target had never been built.** Two blockers, both silent until someone
tried:

- eframe's `accesskit` feature refuses to build with `android-native-activity`,
  which is the backend the manifest's `NativeActivity` needs (`compile_error!`
  in eframe's `lib.rs`). eframe's default features are therefore not taken and
  are split per target: `wgpu` + `default_fonts` everywhere, `accesskit` +
  `glow` + `wayland` + `x11` on the desktop, `android-native-activity` on
  Android.
- `scripts/build-android.sh` passes the API level as `-p`, which cargo-ndk read
  as "package" once it reached 4.x, where the platform is `-P`.

**A codec built per packet never reaches steady state.** The backend created an
`AMediaCodec`, configured it, started it, ran one access unit and deleted it
again - every frame. The session is opened once now, from the first access unit,
and closed when the channel ends.

**`AImageReader_getWindow` does not return the window.** The NDK signature is
`(AImageReader*, /*out*/ ANativeWindow**)`. Declaring it as returning
`ANativeWindow*` and calling it with one argument writes the window through the
second register's garbage address: a SIGSEGV on one run, a null window on the
next. Every FFI signature was then checked against the NDK headers rather than
recalled.

**The usage decides whether the planes can be read at all.** A reader built with
`GPU_SAMPLED_IMAGE | CPU_READ_OFTEN` hands out buffers owned by the GPU;
`AImage_getPlaneData` fails with `-30003 AMEDIA_IMGREADER_CANNOT_LOCK_IMAGE`,
and the channel shows nothing while `units` climbs and `errors` stays at zero.
With `CPU_READ_OFTEN` alone the planes are readable. The decoder takes the
surface either way.

**The reader has to be the stream's own size.** `AMediaCodec` renders the
picture at its **native size whatever the format's `width`/`height` say** - it
does not scale to the surface - and an image reader of any other size produces
`-30003` on every picture. The SDP is not a source for that size: `a=framesize`
is optional, and for two of these cameras its `sprop-parameter-sets` describe a
size the stream does not send. The size is taken from the stream's own sequence
parameter set instead (`monitor_codec::sps`, read on the first access unit that
carries one, which is why the codec is opened lazily). *Known gap:* the
depacketizer prepends the sets it has cached from the SDP to a picture that
arrives without its own, so those two cameras still get the SDP's size; sizing
from the codec's reported output and reopening would close it.

**The vendor abort.** As soon as a decoder renders into an image reader while
the process also drives the wgpu surface, the process aborts within seconds:

```text
Abort message: 'fdsan: attempted to close file descriptor N, expected to be
                unowned, actually owned by unique_fd 0x...'
#01 libc.so (android_fdsan_close_with_tag)
#02 libc.so (close)
#03 /vendor/lib64/libnvrm_sync.so (NvRmSyncFdLegacyClose)
```

Three ruled out, each by experiment rather than by reading:

| Not the cause | How it was ruled out |
| --- | --- |
| The image reader's configuration | Five variants - CPU-only, GPU-only, both, `AImageReader_new`, `acquireNextImage` - all abort identically |
| Vulkan on its own | Pinning wgpu to the GL backend fails to start at all: `WGPU error: Parent device is lost` |
| `MediaCodec` into an image reader | A control app running the same path with **no GPU surface** in the process decodes and hands images over normally |

What is left is the combination: this process's GPU surface and MediaCodec's
surface rendering, meeting in NVIDIA's sync fence handling. It is the driver
closing a descriptor the framework still owns.

**The NDK leaves no way around it, and no zero copy.** `AMediaCodec_getOutputImage`
does not exist in the C API - it is Java only - so a hardware buffer can only be
reached through an image reader, which is the path that aborts. Byte-buffer mode
(`AMediaCodec_getOutputBuffer`) is the only surface-free way to get pictures out
of the codec, and it costs the copy a zero copy design exists to avoid. On this
device the choice is: the surface path with zero copy and an abort, or byte
buffers and a copy.

**Rust's logging is invisible on Android unless it is carried to logcat.** A
`NativeActivity` throws stdout away, so every `tracing` line the viewer emits
was lost, and a start that failed looked exactly like a start that never
happened. `monitor_gui::run_android` installs a subscriber that writes to
logcat (`adb logcat -s xgview`), and `monitor_android` no longer drops
`run_android`'s error: the GL attempt above failed silently for exactly that
reason before the logger existed.

**A codec that will not take `low-latency` does not ignore it, it fails the whole
configuration.** Measured on a Huawei GRL-AL10 (Kirin 970), against cameras the
SHIELD decodes without complaint: every channel sat at `decoded=0 opening=N` with

```text
no picture yet, waiting for the first key frame index=0
  err=decoder configuration failed: AMediaCodec_configure failed with status -10000
```

`-10000` is `AMEDIA_ERROR_UNKNOWN`, what the NDK reports for *any* refusal, so it
names nothing - the failure had to be read out of the framework instead, with
`log.tag.MediaCodec` and `log.tag.ACodec` set to `VERBOSE`:

```text
E OMXNodeInstance: setConfig(...:hisi.decoder.avc, ??(0x6f800006)) ERROR: Undefined(0x80001001)
E ACodec  : decoder can not set low-latency to 1 (err -2147483648)
E ACodec  : [OMX.hisi.video.decoder.avc] configureCodec returning error -2147483648
```

`ACodec` treats the option as part of the configuration rather than as a hint it
may drop, and HiSilicon's decoder answers `OMX_ErrorUndefined` to it - so asking
for low latency costs the whole session. The public NDK cannot be asked whether a
codec supports it (`AMediaCodecInfo` is not in it; checked against NDK r27c's
`media/` headers), so `monitor_codec::amediacodec` asks first and, when the
configuration comes back refused, re-opens the session without the option - one
extra failed configure per session on the devices that will not take it, logged as
"the decoder refused low latency; opening without it". The SHIELD, whose decoder
accepts it, keeps it: nine sessions opened with `low_latency=true` and no fallback.

**The option came back, and the fallback above is why it could.** §17 lost the
flag to an H.265 stream with B-frames - a decoder told to be fast hands pictures
over in the order it decoded them, and a tile showing an older picture after a
newer one reads as a shutter. What brought it back is a twelve frame a second
doorbell: left to reorder, its decoder returned eight pictures once every seven
hundred milliseconds, so the tile froze for three quarters of a second and then
jumped - `shown=695, 80, 86, 75, 7, 7, 7, 7, 7, 7, 7, 7` - and came back `82, 84,
82, 83` once the option was asked for. Asking is only safe with two things in
place: the fallback above, and a memory of the refusal. Without the memory, every
channel on a device that will not take the ask pays a failed configure and then
reads the failure as *the stream* being refused, which is what drops it to
OpenH264 - measured on the GRL-AL10 as four channels at `SW 19.96fps` before, and
`HW` after `LOW_LATENCY_REFUSED` remembered the answer for the process.

The B-frame cost is taken back by measurement rather than by a setting. The NDK
cannot be asked whether a codec takes the option, nor whether a stream reorders,
and the SDP says neither, so `monitor_codec::reorder` counts what the output
does: a picture handed over before the one it follows, twice, and the stream is
taken to need the decoder's reordering - the session is closed and reopened
without the ask, and the depth then costs its few frames of delay, which is the
price of showing the stream in the order it is meant to be seen in. A jump back
by seconds is a replay seeking rather than a picture out of order, and is not
counted - which is what keeps low latency on a recording that is skipped
through. The disorder it watches for is §17's `2, 7, 5, 4, 6, 11, 9, 8, 10`, and
the tests in that module are written against it.

*Note for the next time a codec configure fails:* the verbose framework tags flood
the logcat ring buffer within seconds, and the ordinary `tracing` lines that carry
each channel's state are rolled out first. Set the tags back to `INFO` when done.

---

## 10. What the copies between the decoder and the GPU cost

Measured on the desktop (Windows, Direct3D 11 decoding), eight cameras in a
three-by-three grid, per picture, steady state:

| Stream | `copy_back` | `convert` | `pack` | upload (CPU side) |
| --- | --- | --- | --- | --- |
| 640x480 sub | ~0.6 ms | 0 | ~0.05 ms | ~0.25 ms |
| 2560x1920 main | ~4.8 ms | 0 | ~1.4 ms | ~0.25 ms |

The numbers come from the code itself, every two seconds at debug level:
`xgview::codec` ("where a picture's cost goes") for the first three,
`xgview::video` ("where an upload's cost goes") for the last. The decoder's
`copy_back` is the `av_hwframe_transfer_data` of §7, `convert` is libswscale,
`pack` is the row walk into the padded plane layout of §6, and the upload is the
CPU side of `write_texture` - the transfer itself happens after the call
returns.

**`convert` is always zero on the hardware path.** Every device hands its
picture back as NV12 already, so libswscale never runs; the step is there for
the software path and for a device that answers in another format. Worth knowing
before blaming the converter for anything.

**`copy_back` is the only step that costs**, and it scales with the picture:
0.6 ms at 640x480, 4.8 ms at 2560x1920. At 20 fps that is about 1.2% of a core
per 640x480 channel, and about 10% per 2560x1920 one. `pack` is 0.05 ms at
640x480 and 1.4 ms only at 2560x1920, where the same walk covers sixteen times
as many bytes. The upload's CPU side is a quarter of a millisecond
either way.

**The measurement is what rules the two copy-removing designs out**, rather than
an opinion about them:

- Writing the transfer straight into the padded layout, and pooling the planes
  so the per-picture allocation and its zero fill go away, would remove `pack`:
  0.05 ms at the sizes that matter. The copy it removes is not the cost.
- True zero copy - decoding into the very texture the shader samples - is what
  would remove the 0.6-4.8 ms, and it is not reachable from here:
  - `wgpu::Device::create_texture_from_hal` is public, but the `wgpu_hal::dx12`
    `Texture` it takes has private fields and no constructor from a raw
    resource, and wgpu's Direct3D 12 backend contains no `OpenSharedHandle` at
    all. wgpu cannot be handed an outside texture without patching it.
  - the decoder's textures come from FFmpeg's own Direct3D 11 device while wgpu
    runs on Direct3D 12, and FFmpeg neither creates its pool with the shared
    flags cross-device sharing needs nor accepts a texture we made.
  - the two devices would have to synchronise through a fence wgpu offers no way
    to wait on.

  That is a patched `wgpu-hal`, a change to FFmpeg's hardware path and a
  hand-rolled cross-device fence, against about a tenth of a core per 2560x1920
  channel - and the software path, which is what a machine without a device
  falls back to, would not gain from it at all.

## 11. MJPEG streams the NAS resets, and the delay that hid it

On the Android box over Wi-Fi the two Synology MJPEG substreams (cameras 13 and
14, `multipart/x-mixed-replace` over `http://192.168.17.88:5000`) reconnect
every few seconds, while the desktop - same eight cameras, same configuration,
wired - never does. The report was "the picture is unstable", and the first
thing to fix was that the log did not say why: `reqwest` names only the stage
an HTTP request failed at, so the session failures read `http error: error
decoding response body`. It keeps the reason in the source chain, and walking
that is what turned the stage into the answer:

```text
error decoding response body
  <- error reading a body from connection
    <- Connection reset by peer (os error 104)
```

The peer resets the connection, sometimes before the response starts
(`error sending request ... <- connection error <- Connection reset by peer`).
The NAS's nginx answers the MJPEG request with `transfer-encoding: chunked`,
`connection: keep-alive` and `keep-alive: timeout=20`, and the sessions end
after 7-55 s, so the timeout in that header is not what ends them.

**It is not the client.** Each of these was measured, not assumed:

| Ruled out | How |
| --- | --- |
| Our MJPEG client | The same `MjpegClient` held one session for 120 s on the desktop, and 100 s in a standalone process on the same device (a temporary `examples/mjpeg_soak.rs`, since deleted, which also reported the longest gap between pictures) |
| A server-side session lifetime or an expired `StmKey` | `nc` pulling both URLs from the device ran 90 s in one session, twice, and two concurrent pulls ran 90 s |
| A reader too slow for the server | On the failing sessions: `longest gap 1.22s, quiet for 0.00s before the reset` - the reset arrives immediately after a picture, so the peer kills a live stream, not a stalled one |
| Worker starvation in the runtime | Two MJPEG channels with four CPU-burning loops on the device: 357 windows, zero failures |
| Duplicate sessions for one channel | `/proc/net/tcp` during a failing run shows exactly one connection per channel to port 5000, plus the `TIME_WAIT` of the previous process |

**What does reproduce it** is the app streaming RTSP from `192.168.27.x` at the
same time. The device is on Wi-Fi at `192.168.17.104` (the NAS's own subnet) and
reaches those cameras through the gateway `192.168.17.1`:

| Channels running | Result |
| --- | --- |
| MJPEG only | stable |
| MJPEG + two RTSP from `192.168.17.88:8554` | stable |
| MJPEG + two RTSP from `192.168.27.x` | reset every 7-38 s |
| Two RTSP from `192.168.27.x`, MJPEG pulled by a separate process | that process is reset too; the same pulls with `nc` are not |

So the trigger is the Wi-Fi path carrying routed camera traffic while the app
holds HTTP streams to the NAS, and only `reqwest`-shaped connections feel it.
The mechanism - which of the AP, the router or the NAS decides to reset - was
never pinned down, and three things make it stop: a wired connection (the
desktop, and the box with a cable: 150 s, zero failures), moving the two
cameras to the NAS's own RTSP (`rtsp://192.168.17.88:554/Sms=13.unicast`), or
living with it. It is an environment problem, not one the client can fix, and
it is not specific to Android: what is specific is that the box is the only
device on Wi-Fi.

**The reconnection delay made it worse than it had to be.** `run_channel` had
one `attempt` counter for both jobs - the retry budget and the index into the
backoff - and it was only ever raised, for the life of the channel:

```rust
loop {
    attempt += 1;                       // and never reset
    ...
    let delay = policy.delay_for(attempt);
```

With the default policy (1 s initial, ×1.8, 30 s ceiling) a stream that is cut
every ten seconds walks 1 s, 1.8 s, 3.2 s, 5.8 s, 10.5 s, 18.9 s, 30 s - so
after a minute the picture freezes for up to half a minute between two frames,
and never returns to the short delay. That is the opposite of what the delay is
for: it exists to space out attempts on a stream that will not come up, and
these sessions had just been running.

A session that published at least one picture now resets the counter, which is
the distinction that matters - a time-based rule cannot tell a stream that ran
and dropped from one that connected and never sent anything, because both can
last longer than any threshold. `FrameStore` therefore counts the pictures each
channel has published (`published`), since the sequence number a frame carries
restarts with every session and cannot answer "did this one deliver". A session
that delivered nothing keeps backing off exactly as before, so a camera that is
down is still left alone.

After the change, over Wi-Fi with the same eight cameras: every failure logged
`attempt=1`, and the gaps between failures match a delay of about one second on
top of the session's own lifetime (`16:57:10.891 → 16:57:18.600` is 7.7 s = a
6.76 s session + ~0.9 s). The tiles flicker instead of freezing.

## 12. An Android 5.1 box: installable, but not drawable

The question was whether the Mi Box 3 Pro (Android TV 5.1, MediaTek MT8693)
could run the viewer. Measured first, because most of the answer is in the
device rather than in the code:

| | |
| --- | --- |
| `ro.build.version.sdk` | 22 (Android 5.1) |
| `ro.product.cpu.abi` | `arm64-v8a` - the artifact's ABI, no second build needed |
| Memory / display | 1.9 GB / 1920x1080 |
| `dumpsys SurfaceFlinger` | `PowerVR Rogue GX6250, OpenGL ES 3.1 build 1.4@3443629` |
| `ro.opengles.version` | `0x30000` - the legacy property lags the driver |
| `libvulkan.so` | absent from `/system/lib{,64}` and `/vendor/lib{,64}` |

`readelf -d` on `libmonitor_android.so` shows only `liblog`, `libandroid`,
`libdl`, `libmediandk`, `libm` and `libc` as `NEEDED`, all of which API 21
ships, and no reference to `AImageReader` or any other API 24 symbol. Lowering
`minSdk` to 22 is therefore enough to install it, and the activity does start:
`winit: App Resumed - is running`. It then aborts:

```text
panicked: called glObjectLabel but it was not loaded
  location=glow-0.16.0/src/gl46.rs:4515:5
panicked: panic in a function that cannot unwind
```

With no Vulkan, wgpu takes its GL backend, which calls `glObjectLabel` on every
resource that carries a label - `glObjectLabel` is core in GLES 3.2 and comes
with `GL_KHR_debug` in 3.1, and the driver offers neither. wgpu asks EGL for a
3.0 context by default (`gles_context_attributes.push(3)`, with
`Gles3MinorVersion::Automatic`); asking for 3.1 was tried and returned the same
panic (`WGPU_GLES_MINOR_VERSION=1`, honoured through
`BackendOptions::from_env_or_default`), so the entry point is missing from the
driver's contexts outright.

**So the limit is the driver's GLES feature set, not the Android version.** An
upgrade to Android 6 changes neither half of the problem: API 23 is still below
the floor the APK installs at, and the feature set travels with the firmware's
GPU driver, so whether a newer one offers `GL_KHR_debug` is a coin flip that
can only be settled by upgrading and measuring again. Making this box work
would mean a second renderer (`egui_glow` plus a GL path for the video
textures), which is the thing the device is not worth, so the floor was set at
28 rather than letting a device install an app that aborts on its first frame
(see §18 for why it later moved to 27).

**The panic hook earned its place here.** Without it the only trace was
`SIGABRT` with a backtrace ending inside our own `.so`: a Rust panic cannot
unwind out of `android_main`, an `extern "C"` entry point, and its message goes
to stderr, which a `NativeActivity` throws away. `install_panic_hook` sends the
message and the source location to logcat, and is what produced the three lines
above.

## 13. Two bugs behind "the first and the eighth tile stay black"

On a Galaxy S22+ (Android 16, Qualcomm) two of eight channels never showed a
picture, and their tiles restarted the session every ~21 s. Both causes were
ours, and neither was where the symptom pointed.

**A read cancelled part way through a packet loses the framing.** `run_session`
bounded its wait for media with `tokio::time::timeout(wait, client.read_media())`,
and `wait` collapses towards zero as a session goes without a picture. A timeout
that fires while `read_exact` is half way through an interleaved payload takes the
bytes it has already consumed with it: the stream is then read at the wrong
offset, the next `next_packet` finds a byte that is not `$`, tries to parse the
payload as a status line and reports

```text
rtsp error: read status line: stream did not contain valid UTF-8
```

which is why the session restarted at ~21 s - the pre-first-picture stall
deadline - for as long as the channel had no decoder to show a picture. The
fix separates waiting from reading: `RtspClient::wait_for_media` peeks
(`fill_buf`, and the RTP socket's `readable` on the datagram transport), which is
cancel-safe, and only then is a packet read, with no timeout around it. Nothing
is ever half consumed, so the wait can be cut wherever it lands. (The session
read stays unbounded on purpose — a deadline that fires mid packet is the bug
this section is about; what is bounded is the handshake before it, where the
client can be dropped whole. See §16.)

**A codec configured without parameter sets is refused.** The other half was
that the two streams carried no `sprop-parameter-sets` in their `SDP`, and the
decoder was configured from the session rather than from the stream:

| | |
| --- | --- |
| the two that failed | `session negotiated ... sets=[]` |
| the ones that worked | `session negotiated ... sets=[(7, 11), (8, 4)]` |
| the refusal | `AMediaCodec_configure failed with status -10000` |

With the format reduced to a mime, `low-latency` and `color-format` - no size,
no `csd-0`/`csd-1` - Qualcomm refuses to configure at all rather than reading
either from the bitstream; NVIDIA answers the same format fine, which is why the
same two streams are healthy on the Shield TV and were never the camera's fault.
The codec is now opened from the first access unit instead, which is what the
pipeline has prepended the cached sets to: `csd-0` and `csd-1` come from the
NAL units it carries, and the size from `sps::picture_size`, so the geometry
reported for the channel is the stream's own rather than a guess.

**The measurement that mattered was the reduced one.** The full grid looked like
a device refusing eight hardware decoders - two of eight channels failing is
exactly what a concurrent-instance limit looks like, and that was written down
here as the cause before it was checked. Re-running with *only* those two
channels enabled failed identically, in a process with no other decoder in it,
which is what ruled the limit out and pointed at the configuration instead. A
symptom that scales with the grid is not evidence that the grid is the cause;
narrow the input until it stops.

After both fixes, on the phone over Wi-Fi: 150 s with no session failure (eight
before), and with all eight cameras the grid shows eight pictures - `cannot
configure` none, `session failed` none, every channel decoding 27-49 pictures
per two second window, plus the two MJPEG substreams.

## 14. What egui remembers under a widget's id

Two bugs on a SHIELD TV, both from the same property: the state egui keeps per
widget is keyed by the widget's `Id`, and an `Id` here is a *position in the Ui
tree*, not an identity. A form that is drawn again for other data - the camera
edit dialog, once per camera - gives the same positions to different values.

**The soft keyboard came up on a button.** It was raised by asking "is the
focused widget a text field?" of the state egui exposes for exactly that: a
`TextEditState` under the focused id means the widget is one -
`TextEdit::load_state(ctx, focused).is_some()`, and a text field is the only
widget that keeps one. But `TextEditState::store` uses
`Data::insert_persisted`, so that state outlives the field for the whole
process. Once a dialog with fields had been opened, the first camera row's
transport button - an ordinary `small_button`, drawn at a position that answer
had been stored for - said yes, and the remote raised the keyboard over the wall.

It is asked of the navigation layer now, which is the application's own
registry: a control is a field when it registered as `Kind::Text`. `Kind` is
already the thing the arrow walk reads to know which keys a control keeps for
itself, so the two agree by construction, and nothing else in the application
can answer "yes" by accident. A `DragValue` has to count as well: egui hands its
keyboard-edit mode a `TextEdit` (`widgets/drag_value.rs`), and on a device with
no keyboard of its own that is where a number is typed.

**The caret started in the middle of the next camera's name.** Same state, other
field of it: `TextEditState` carries the cursor. egui places a caret only when
the state has none - `default_cursor_range = CCursorRange::one(galley.end())`
in `widgets/text_edit/builder.rs` - so the *first* dialog opened in a process
put the caret after the last character, and every one after it inherited the
character index the previous camera's editing had left behind: 2, in the middle
of a longer name.

The dialog drops the field's state as it appears, before the first frame the
field is drawn with the focus. The request is made a frame earlier than that
(the hand-off asks for the focus after the window has been drawn), so egui reads
a clean state and applies its own default, with no frame in which the caret is
seen to jump.

The lesson both bugs share: anything egui keys on a widget's `Id` - text edit
state, the cursor, a grid's column widths, a scroll area's offset - is shared
between every use of that position. Reusing a form for other data reuses all of
it, and `insert_persisted` means it is never cleaned up on its own.

---

## 15. OSD font sizing: DPI-independent and tile-proportional

The on-screen display burned into each tile corner has to look the same on a
1080p Android TV with a large system scale and a 1080p desktop with none, and it
has to scale with the tile it sits on rather than with the screen. egui's font
unit is a logical point, and the renderer multiplies it by `pixels_per_point`
(`ppp`) to reach physical pixels, so a fixed logical size drifts with the system
DPI setting - exactly the inconsistency that was showing up.

**The rule.** Do the whole calculation in physical pixels, then divide by `ppp`
to hand egui logical points. The rendered physical size is then independent of
`ppp`:

```rust
fn of(body: Rect, ppp: f32, screen_min: f32) -> Self {
    let min = body.width().min(body.height()) * ppp;
    let f = (screen_min / 1080.0).max(1.0);
    Self {
        font: (min * 0.045).clamp(7.0 * f, 28.0 * f) / ppp,
        inset: (min * 0.0125).clamp(1.0 * f, 10.0 * f) / ppp,
    }
}
```

Three layers, each in `crates/monitor_gui/src/grid.rs`:

1. **Base size** (`OsdMetrics::of`). `min` is the tile's physical short side
   (`body` is logical, so multiply by `ppp`). The proportional part `min * 0.045`
   is already DPI-independent on its own - `min_logical * ppp = min_physical` -
   and only the `clamp` would have reintroduced the dependency, had its bounds
   stayed in logical points. Putting the bounds in physical pixels and dividing
   by `ppp` afterwards keeps the clamped value DPI-independent too.
2. **Type scale** (`osd`). `NAME_SCALE = 1.2` for channel names, `MEASURE_SCALE
   = 0.8` for bitrate / fps / format.
3. **Final size** (`osd_corner`). `size = m.font * scale`, handed to
   `FontId::monospace`; line height is `size * 1.25`.

**The screen factor `f`.** A tile-proportional size alone leaves 2K and 4K
looking small: a 28 px ceiling is 28 physical pixels whatever the screen, and on
a denser 4K panel that is visually smaller. `f = (screen_min / 1080).max(1.0)`
scales the clamp bounds linearly above 1080p and leaves smaller screens alone -
no fixed multiplier, no step. The bounds move with it, so the whole OSD grows on
a larger screen rather than only the tiles that hit the ceiling:

| Screen | `f` | font clamp (physical px) | 1×1 tile | 2×2 tile | 4×4 tile |
| --- | --- | --- | --- | --- | --- |
| 1080p | 1.00 | 7 - 28 | 28 | 24 | 12 |
| 1440p | 1.33 | 9.3 - 37.3 | 37.3 | 37.3 | 16.2 |
| 2160p (4K) | 2.00 | 14 - 56 | 56 | 56 | 24.3 |

**Why the bounds are 7 and 28.** The ceiling sets the 1×1 tile size and the
gradient above it; the floor keeps a small tile legible. The values were walked
to, not chosen:

| Ceiling tried | Result |
| --- | --- |
| 12 (logical points, the original) | 1×1 through 4×4 all hit the ceiling - no visible gradient |
| 12 (physical, DPI-independent) | 1080p right, 2K / 4K too small |
| 64.8 (a 1440p tile reference) | far too large |
| 32 | slightly large |
| 28 | right on 1080p; with the screen factor, right on 2K / 4K too |

Implemented in `OsdMetrics::of` and `osd` in `crates/monitor_gui/src/grid.rs`.

---

## 16. Establishing a session: the part that had no deadline

**The gap hid under the two failures that always worked.** Only the TCP `connect`
was bounded (10 s). A refused connection and an unreachable host were therefore
always handled — `ECONNREFUSED` at once, the 10 s connect timeout when the SYN is
dropped — and that is probably why nothing looked wrong for as long as it did.
The third case was left open: the peer accepts the connection and then stops
answering. `OPTIONS` / `DESCRIBE` / `SETUP` / `PLAY` each write a request and wait
for the answer, and every one of those waits was unbounded. A camera at its limit
of concurrent sessions answers the connection and stays quiet; a middlebox can
swallow the flow the same way. MJPEG had the identical hole: `connect_timeout(10 s)`
covered the TCP connect, and the response headers had no deadline at all.

The stall detector of §8 does not cover any of this. It lives inside the packet
loop, which is reached only once `PLAY` has returned, so a channel that never got
that far sat on `Connecting` for good — no `retry in N ms`, no `Stalled`, no
`session failed` in the log — and `run_channel` never got the chance to retry,
because its backoff sits after the call that would not return.

**One deadline around the whole exchange.** `SessionSettings` carries it
(`handshake_timeout_ms` in the panel, default 15 s, beside the retry timings) and
bounds the four requests *together* rather than each of them. When it fires the
client is dropped rather than patched, which is what makes an overall deadline
safe here where a deadline mid packet is not (§13). The budget is generous in the
only unit that matters, round trips: four of them at 300 ms RTT is 1.2 s, so
latency alone almost never needs it raised. What needs it is loss — one TCP
retransmission timeout is a second or more — or a camera that is slow to answer
at all, which is why it is configurable rather than fixed.

**The deadline names the request it was waiting on.** `RtspStage` is stamped
before each step of `start_with_transport`, so the failure reads

```text
the session handshake timed out after 15 s during SETUP
```

and the `warn` line carries `stage = Some(Setup)`. That is not decoration: the
first half of the handshake and the second half mean different things, and only
one of them is worth answering with the other transport. It is also the one part
of this that can be tested cheaply — a listener that accepts and never answers,
given an explicit 100 ms budget rather than 15 s, because the budget is a
parameter.

**A silence is an answer too, once it comes late enough.** The fallback to TCP
existed for exactly one case: a `461` to `SETUP`, which go2rtc answers on purpose
so that a client asking for UDP first falls back. A UDP handshake that goes quiet
from `SETUP` onwards is the same kind of answer, and on a routed or NATed path it
usually means the datagrams are being dropped while the TCP connection the
handshake is running over is plainly working. It now falls back as well. A
silence at `OPTIONS` or `DESCRIBE` does not: that is the control connection
itself, and the other transport would only repeat it at the price of a second
deadline. The cost is real and paid where it is incurred — a genuinely dead UDP
camera now spends two deadlines per attempt before the backoff starts, where it
used to spend one.

**The settings are read, not remembered.** The reconnect timings used to be
written to the config and never looked at again: each channel kept the copy its
supervisor was spawned with, so the sliders did nothing until a restart. The
policy and the handshake budget now live in one shared `SessionSettings`, read
afresh at the top of every attempt — a channel in backoff takes the new timing at
its next retry, a channel stuck handshaking takes the new budget at its next
attempt, and neither is reopened for it. The decoder preference is deliberately
not treated this way: a decoder is chosen when a session opens (§7), so that one
still reopens the channels. The panel note that claimed a change "applies to the
connections opened afterwards" was wrong the moment this landed, and has been
reworded.

**The receiver report carries the numbers it always had names for.**
`packets_lost` and `jitter` went out as `0, 0` whatever the link was doing, which
tells a camera that adapts to receiver reports that everything is fine exactly
when it is not. They are now the cumulative count of the gaps the sequence
numbers showed — zero on TCP, which delivers in order — and RFC 3550's
interarrival jitter, `J += (|D| - J) / 16`, taken between consecutive packets so
that the RTP timestamp's 13 hour wrap is not read as one enormous jitter, scaled
by the clock rate the SDP announced (90000 when it says nothing). Two caveats
worth keeping: the lost count is the gaps *observed*, not RFC 3550's
`expected - received`, so duplicates and reordering make it read a little high;
and the arrival times are taken in the async loop rather than at the socket, so
our own scheduling delay is inside the jitter — a busy sixteen-channel wall
reports more jitter than the wire carries.

**Still unbounded, on purpose.** Two things this did not change. A reordered UDP
packet is still written off as lost rather than held for its neighbours: a
reorder buffer would buy back the occasional whole picture at the price of
adding latency to every picture, and that trade was not taken. And the write
path has no deadline — a send buffer that fills blocks the pump — which is left
as the back-pressure it is.

---

## 17. H.265: decoded on every platform

*Landed 2026-10-13, opening 1.4. The desktop and Android halves are both
implemented and measured — "What landed" first, then the parts only found on the
way there.*

**What landed.** An H.265 camera has now been in front of the viewer:
`rtsp://192.168.17.87:8554/webcam`, a gortsplib relay whose SDP names `H265` at
90000 and advertises its sets as `sprop-vps` / `sprop-sps` / `sprop-pps`, with
no `a=framesize`. It decodes at 30 fps with `errors=0` on every package - `HW` on
Direct3D 11, on CUDA in WSL, and through `AMediaCodec` on a SHIELD, `SW` on the
CPU when asked for. Four pieces did it:

- `monitor_core::hevc`, a sibling of `h264.rs` rather than a shared body: the
  two byte header (`(byte0 >> 1) & 0x3f`), VPS / SPS / PPS as types 32 / 33 /
  34, the aggregation packet 48 with its two byte length prefixes, the fragment
  unit 49 whose `FuType` rebuilds the header, and key frames found by IRAP type
  16-23. The parts of `h264.rs` that are not codec specific carry over
  unchanged: closing a picture on a timestamp change or the marker, caching the
  sets and replaying them VPS, SPS, PPS before a picture that brings none, and
  `invalidate_current` on a sequence gap.
- `rtsp::parse_parameter_sets` now also collects `sprop-vps` / `sprop-sps` /
  `sprop-pps`; the depacketizer keys them by the type inside each NAL, so the
  order the camera lists them in (`{pps, sps, vps}` here) is not relied on.
- `run_session` picks the depacketizer from the codec, and `video_decoder`
  releases H.265 — and its hardware preference — everywhere now. The H.264-only
  calls beside the decode loop are guarded by the codec.
- `monitor_codec::sps` gained `hevc_picture_size`, and `decode_parameter_sets`
  returns H.264's SPS and PPS or H.265's VPS, SPS and PPS in the order a decoder
  reads them. That was Android's half: `AMediaCodec` is opened with the sets in
  `csd-0`..`csd-2` and a size, and refuses every picture when the size is not
  the stream's (`-30003`, §9). Measured on a SHIELD: H.265 at 1920x1080, `HW`,
  30 fps, `errors=0`, `csd=[24, 62, 7]`.

**The decoder half was already in place**, which is not what was expected. `Codec`
has carried `H265` for a while — `from_encoding` answers both `H265` and `HEVC`,
`mime()` answers `video/hevc` — and the FFmpeg backend already maps it:

```rust
let id = match config.codec {
    Codec::H264 => Id::H264,
    Codec::H265 => Id::HEVC,
```

So `create_decoder(Codec::H265)` already returns the FFmpeg decoder on the
desktop and `AMediaCodec` on Android. The hardware path of §7 needs no change
either: its `Device` table is keyed on the device and its pixel format, not on
the codec, and libavcodec picks the HEVC mode of DXVA / VAAPI / CUDA itself.
FFmpeg's software H.265 decoder is in the build, so hardware-refused-software-
retried works as it does for H.264. NV12, the texture path of §6, the stall
detector of §8 and everything above the decoder are untouched.

**Where the GPU is, platform by platform.** That last sentence - libavcodec
picking the mode itself - holds only where the hwaccel was actually compiled in,
and the packages do not all get their decoder the same way:

* **Windows** links vcpkg's `ffmpeg:x64-windows`, a full build: the HEVC DXVA and
  CUDA modes are in it, and H.265 decodes on the GPU (measured: `HW`, D3D11).
* **Linux** builds its own trimmed FFmpeg (`scripts/build-linux.sh`,
  `--disable-everything`), and there `--enable-vaapi` / `--enable-nvdec` bring in
  only the framework - the per-codec module is what libavcodec opens, and just
  `h264_vaapi` and `h264_nvdec` were named. H.265 decoded on the CPU with a CUDA
  device open beside it. Fixed by naming `hevc_vaapi` and `hevc_nvdec` as well,
  and by folding the hwaccel set into the marker that keys the FFmpeg tree - which
  it was not, so a machine with the libraries already cached kept the H.264-only
  build and the new flags were never compiled. Measured after: 8-14 ms a picture
  through CUDA against about 34 on the CPU.
* **macOS** does not build FFmpeg at all (`scripts/build-macos.sh` links the
  `~/opt/ffmpeg` prefix through pkg-config), and that prefix is a near-default
  source build (`MACOS-SETUP.txt` 4B) or Homebrew's - neither disables anything,
  so `hevc_videotoolbox` is in it. It is also the one platform where the tile
  lied. A mid-2012 MacBook Pro (Intel HD Graphics 4000) showed `HW` on H.265,
  although that GPU has no HEVC decoder and the pictures were decoded on the CPU.
  Two things line up to cause it. FFmpeg asks VideoToolbox for HEVC with
  `EnableHardwareAcceleratedVideoDecoder` rather than `Require...` - software
  fallback allowed, where every other codec gets `Require`
  (`libavcodec/videotoolbox.c`) - so a session is created on a machine with no
  HEVC hardware; and VideoToolbox hands its pictures over in
  `AV_PIX_FMT_VIDEOTOOLBOX` whichever of its two decoders produced them, so the
  format the badge reads carries no answer. The check is put to the system
  instead: `VTIsHardwareDecodeSupported` (macOS 10.13+) is asked before a device
  is opened, and a codec this machine has no hardware decoder for is not offered
  to VideoToolbox at all - it decodes through FFmpeg's software HEVC and the tile
  reads `SW`. H.264 is unaffected (HD 4000 has that decoder), so `HW` still means
  `HW` where there is one. The fix is not yet run on that Mac; what it is expected
  to show is H.264 `HW`, H.265 `SW`.
* **Android** is not FFmpeg at all: it decodes through `AMediaCodec`, the
  platform's own decoder, so there is no hwaccel to compile in and no cache to
  key - and no software fallback for HEVC either.

The lesson for a trimmed build: each codec's hwaccel has to be named one by one,
and the cache that skips the build has to be keyed on that set. The Linux package
had neither, and decoded H.265 on the CPU because of it.

**Android, and how it differed.** The platform decoder is opened from the first
access unit and built to a size, so the two things FFmpeg had been reading out of
the bitstream for free had to be read here instead: a HEVC sequence parameter set
parser for the size, and the parameter sets as separate `csd-N` buffers - VPS,
SPS and PPS, where the H.264 path wrote SPS and PPS. Both are in
`monitor_codec::sps` now (`hevc_picture_size`, `decode_parameter_sets`), and
`amediacodec.rs` fills `csd-0`.. in the order they come back in.

There is no software H.265 on Android - OpenH264 is H.264 alone - so an HEVC
stream a device's own decoder will not take has nowhere to fall back to and
shows the placeholder, where an H.264 one still falls to OpenH264.

**Low latency is safe only on a stream that does not reorder.** The decoders were
opened in low latency mode on purpose - `low-latency` on Android,
`AV_CODEC_FLAG_LOW_DELAY` on the desktop - which was fine while every camera was
H.264 with no B-frames: there is nothing to put back in order, so nothing is
lost. This H.265 stream has B-frames, and a decoder told to be fast hands its
pictures over in the order it decoded them - `2, 7, 5, 4, 6, 11, 9, 8, 10` - so
the tile showed a picture and then an older one, over and over, which reads as a
regular shudder (the report was "it plays a bit, jumps back, plays, jumps
back"). Both flags are gone: the decoder reorders by the presentation times it
was given, and a stream that needs no reordering pays nothing for the freedom.
The order measured after the change is strictly one frame after the next. The
cost on a reordered stream is its reorder depth, a few frames - the price of
showing it in order at all.

**One way the picture would still be wrong once it decodes.**

- **Ten bits.** `Main 10` is a different problem: the whole path is NV12, eight
  bits per sample, one layout. A ten bit stream would fail at decode or at the
  copy back, not at the depacketizer. Still open — what landed is `Main` (eight
  bit).

The colour matrix, once named here as a second fault, is no longer one: the
fragment shader of §6 now writes the matrix and the range of every
`DecodedFrame` from `ColorSpace`, so an H.265 stream tagged BT.709 is read as
BT.709 with no change to the WGSL.

**What happens today if one is plugged in.** On the desktop it decodes and shows
its picture, hardware first and software if the GPU will not have it. On Android
nothing breaks but nothing shows: the channel connects, negotiates, keeps
reporting its statistics and shows a placeholder, with a single `no decoder for
this codec` warning to say why — deliberate, so an unsupported stream looks like
a waiting tile rather than a connection that never stops reconnecting.

**How the work was cut, and what it leaves.** The desktop step needed neither
the SPS parser nor Android: the depacketizer plus the guards, with FFmpeg left
to learn the size from the stream, put a picture on a desktop — this is what
landed. The second step is Android: the SPS reader and the CSD layout above.

**For whoever buys the cameras.** `Main` (eight bit) rather than `Main 10`, and
a model that still offers an H.264 profile on another stream — the H.264 sub
stream is what an Android viewer can show today, and what any machine can fall
back to.

## 18. The floor moves to 27: a Mi Pad 4 that could not be installed

A Mi Pad 4 (Snapdragon 660, Adreno 512) refused the APK with the installer's
generic "there was a problem parsing the package". The package itself was
sound: the cause was in `AndroidManifest.xml`, whose `minSdkVersion` was 28
while the tablet runs MIUI 10.3.2 on **Android 8.1, which is API 27**. The
PackageManager rejects a manifest asking for a newer platform than the device
offers (`INSTALL_FAILED_OLDER_SDK`), and the installer reports that as the same
parse failure it shows for a truncated download, which is what makes this worth
writing down. The ABI was never in question: the tablet is `arm64-v8a`, the one
the build produces.

The floor of 28 came from §12, and that reasoning does not cover this device. It
was about a driver - the MT8693's PowerVR has no Vulkan and no `GL_KHR_debug`,
so wgpu's GL backend finds no `glObjectLabel` and the process aborts on its
first frame. An Adreno 512 has Vulkan, so wgpu should take its Vulkan backend
and never reach that GL path at all. That is the assumption to confirm on the
device; if it does not hold, §12's panic hook is what will name the failure in
`adb logcat -s xgview` rather than leaving a `SIGABRT` with no message.

Nothing else in the tree needs API 28, which is why lowering the floor is the
whole fix:

- The native library's `NEEDED` list stays what §12 measured - `liblog`,
  `libandroid`, `libdl`, `libmediandk`, `libm`, `libc`, all API 21.
- The Android decoder asks `AMediaCodec` and `AMediaFormat` only (API 21), and
  reads pictures out in byte-buffer mode rather than through an `AImageReader`
  (API 24); see §9 for why that path was chosen.
- The configuration export already branches below Android 10: the
  `MediaStore` route is `Q` and up, and the plain write below it needs
  `WRITE_EXTERNAL_STORAGE`, which the manifest declares with
  `android:maxSdkVersion="28"` - so API 27 still holds the permission that
  route depends on.

`minSdk` is 27 now, and both build scripts were moved with it - the API level
the library is compiled against should not sit above the one the manifest
installs on (`-Api` in `scripts/build-android.ps1`, `API` in
`scripts/build-android.sh`).

## 19. Vulkan 1.0, caught: a version gate, and a restart that has to terminate

*OPPO PBAM00 (Snapdragon 450, Adreno 506), Android 8.1 / API 27 — 2026-10-07*

§12 left this device family on a marker: a launch that loses its Vulkan device
writes a file, the next launch reads it and takes the GL backend. It works, but
the first launch always dies - and it dies the loudest way there is, `SIGABRT`
with a backtrace ending inside our own `.so`. The work here is making that first
launch survivable, on the same package, without giving up the marker.

**The device, measured.** `ro.build.version.sdk` is 27, and `pm list features`
carries `android.hardware.vulkan.version=4194307` - `VK_MAKE_VERSION(1, 0, 3)`.
So wgpu does take its Vulkan backend (an Adreno 506 has one), enumerates an
adapter, is handed a device, and loses that device while the first
`create_render_pipeline` is built.

**Which of the two endings it is decides everything.** The logcat line

```text
E xgview: panicked wgpu error: Validation Error
  In Device::create_render_pipeline, label = 'egui_pipeline'
    Parent device is lost
```

is emitted by our own panic hook, so the path is a Rust panic, not a driver
calling `abort()` - a distinction that cannot be made from the `SIGABRT` alone,
because both end in one. It also is not a caller's `unwrap`: wgpu 25's
`create_render_pipeline` is infallible to its caller and the panic comes from
wgpu's own uncaptured-error handler. That matters because a panic is catchable
and an `abort()` is not.

**The catch has to sit inside `run_android`, not around `android_main`.**
`android-activity` 0.6.1 already wraps its call to `android_main` in a
`catch_unwind` (`native_activity/glue.rs`, `rust_glue_entry`). It cannot help:
our entry point is `extern "C"`, a nounwind boundary, so Rust aborts *inside* it
before the panic ever reaches the glue. That is the `panic in a function that
cannot unwind` §12 recorded, and the `SIGABRT` on `name: android_main`. A
`catch_unwind` around `eframe::run_native` is inside that boundary, which is what
makes it the first place the panic can actually be intercepted.

**The fallback is a new process, because a retry is not available.** winit
allows one event loop per process on Android - `EventLoop can't be recreated`,
which this project has hit before - so a caught panic cannot be answered by
re-running the loop on the GL backend. The activity schedules
`AlarmManager` + `PendingIntent` before the process goes away instead; the alarm
is held by `system_server`, so it outlives the exit and brings the wall back
without a remote. Measured: process gone at `19:59:53.192`, the next one up at
`19:59:58.520`. Five seconds, and the 700 ms alarm is not what costs - cold
starting the 13 MB `.so` is.

**The gate is the main path; the catch is the net under it.** A driver's
behaviour cannot be asked about in advance, but its version can:
`PackageManager.hasSystemFeature(FEATURE_VULKAN_HARDWARE_VERSION, 0x401000)` is
"Vulkan 1.1 or better", and this device reports `4194307`, so it answers
`false`. Being sent to GL up front is worth more than recovering well, so the
gate is asked first and the catch exists for the drivers it cannot name. The
gate lives in Java because `PackageManager` is a Java API - and the handoff to
the native side is a marker file written from `onCreate` **before**
`super.onCreate`, because `android-activity` starts the native thread inside
`super.onCreate` and anything written after that races it. The ordering, not the
file, is the reason the split is where it is. The backend itself is asked for in
egui-wgpu's setup - `instance_descriptor.backends` - and not through the
`WGPU_BACKEND` variable the first version set: that meant `std::env::set_var` in
a process which, by then, already had threads, which the standard library does
not promise is safe. Overriding the one field keeps the rest of egui-wgpu's
descriptor, including the `WGPU_GLES_MINOR_VERSION` knob inside
`BackendOptions::from_env_or_default`.

**Two shapes of the state machine were wrong, and neither was visible from a
single run.** Both were found by walking the states before trusting them:

- `force-vulkan` - the switch that overrides the gate so the fallback can be
  exercised on the very device the gate keeps off Vulkan - first overrode the
  attempt marker as well. The restart it triggered then forced Vulkan again, so
  the device restarted in a loop. The switch overrides the *gate* only; a
  previous abort always wins.
- a launch that comes back on GL and panics there would restart forever, and a
  device that can draw on neither backend (§12's PowerVR: GLES 3.1 without
  `GL_KHR_debug`) would never come to rest. A restart only happens where there
  is a backend left to come back on, which means only out of a Vulkan launch; a
  GL panic is reported and left down, as it was before any of this.

Both were cells of one table, so the table is where it now lives:
`monitor_gui::backend` holds the decision, out of `run_android`, and its tests
read every combination of the three markers on the host - including the
composition of the two tables, which asserts the invariant neither wrong shape
respected. The old code was Android-only, so the only way to check a cell was to
flash a device and try it.

**A panic after the renderer is up is not a launch that could not draw.** The
`catch_unwind` covers the whole life of the process, not just its start, which
gave the state machine a third way to be wrong: a panic on the main thread hours
into a run would write the attempt marker and pin a device that had been drawing
perfectly to GL for good. One `AtomicBool`, set at the top of the app-creator
closure - which eframe calls after `Painter::set_window` built the very pipeline
these drivers fail, and before the first frame (`native/wgpu_integration.rs`,
`set_window` then `app_creator`) - tells the two apart. Before it: the marker and
the GL fallback. After it: a restart, with the markers left alone, because the
backend has plainly worked. The restart is capped as well, three within ten
minutes, counted in shared preferences so the count outlives what it counts; past
that the process is left down rather than fed back into a deterministic panic.
The way out is `_exit` and not `std::process::exit`: the libc exit path runs
`atexit` handlers and flushes, through a driver that has already failed once.

**The attempt marker stopped being permanent.** It is a claim about the
environment that wrote it, so `MainActivity` now drops it when the app version or
`Build.FINGERPRINT` has changed - a fixed app or a fixed driver is exactly what
would make it a lie, and without this one bad launch kept a device off Vulkan for
ever. The gate was already self-clearing for the same reason; this is that idea
applied to the other half.

**What was measured, and one thing that was not.** On the device: the gate sends
the first launch to GL with no panic at all; `force-vulkan` produces the full
sequence - panic caught, payload logged, no `SIGABRT`
(`logcat -d | grep -E 'Fatal signal|Abort message'` is empty), and the wall back
on GL by itself. Not measured: the GL-panics-therefore-no-restart branch, which the
OPPO cannot exercise because its GL driver works and there is no switch to make
it fail. The marker written *before* Vulkan is tried is what covers even that
case - a panic that cannot be caught (one raised while already unwinding, say)
still leaves the mark, so the launch after it lands on GL rather than repeating.

## 20. go2rtc frames the video on another interleaved channel

*Two live channels, the second one a go2rtc re-publish of the first camera —
2026-10-09*

A wall with two live RTSP channels: the first is a camera pulled directly
(`rtsp://192.168.27.40:88/videoSub`), the second the same camera re-published by
go2rtc (`rtsp://192.168.17.88:8554/cam_front_door_2`). The first tile streams;
the second sits on `connecting` for good. The same URL plays in VLC and
`ffplay`, so the stream and the credentials are not in question.

**The client assumed channel 0 is the video.** `RtspClient` framed the video
track with `SETUP ... interleaved=0-1` and then treated *every* interleaved
channel except 0 as RTCP:

```rust
let (channel, payload) = self.read_interleaved().await?;
MediaPacket::Rtp  if channel == 0
MediaPacket::Rtcp otherwise
```

That holds for the camera - asked for `0-1`, it answers `0-1` and sends the
video there. It does not hold for go2rtc. RFC 2326 lets the server choose its
own channels, and go2rtc numbers them by **track index**: its SDP lists the
audio track first (`a=control:trackID=0`, PCMU) and the video second (`trackID=1`,
H264), so the video is framed on `2-3` whatever the client asked for. The client
read channel 2, called it RTCP, and threw the video away - no picture ever
reached the decoder, so the tile never left `connecting` (the stall detector
eventually recycled it, but nothing was ever going to decode).

**Measured with the handshake dumped by hand**, first against go2rtc:

```text
track[0] media=audio enc=PCMU  pt=96 control=trackID=0
track[1] media=video enc=H264  pt=97 control=trackID=1
SETUP video control="trackID=1" interleaved=0-1
12s window: rtp_packets=0 rtcp_packets=782   rtp_bytes=0
```

and, with the raw channels printed, the 782 "RTCP" packets were all on channel
**2**, payload type 97 - plainly the video, discarded. The camera, by contrast,
answered `0-1` and put its video (`pt=96`) on channel 0, which is why it had
always worked.

**The pair the server answers with is the client's.** `SETUP` now reads the
`interleaved=RTP-RTCP` parameter out of the answer's `Transport` header, keeps
it on the client as `(rtp, rtcp)`, and frames from there: `read_media` compares
against the negotiated RTP channel, and a receiver report goes out on the
negotiated RTCP channel instead of a hardcoded channel 1. When the answer names
no pair, the requested `0-1` stands, so nothing changes for a camera that
answers the way it was asked. After the change, the same go2rtc URL:

```text
SETUP video control="trackID=1" interleaved=0-1
SETUP -> channel 2
12s window: rtp_packets=766 rtcp_packets=0 rtp_bytes=964949 first_pt=Some(97)
```

The regression test (`rtsp::tests::reads_the_video_from_the_channel_the_server_confirmed`)
runs an SDP with audio ahead of video and a server that answers `interleaved=2-3`
whatever was requested, then asserts the video RTP framed on channel 2 is
delivered as `MediaPacket::Rtp`.

**What generalises.** A device list ordered audio-first is the tell: a server
that numbers channels by track order will hand the video a pair other than the
requested one exactly when a track precedes it. Honouring the answer rather than
the request is the fix; the request was only ever a suggestion.

## 21. A camera that names no sub stream still has one

*A 192.168.27.40-49 block of FOSCAMs and one Reolink — 2026-10-09*

Adding the block by scan, one camera came up with a real sub stream address
while the rest only had an inferred one. The guess was right - FOSCAM's
`/videoMain` -> `/videoSub` is in the inference table - but the question was why
one camera could be *discovered* and the others could not.

**Both kinds answer ONVIF; the difference is the profile names.** Probing the
block: `.40`-`.48` are FOSCAM (ONVIF on `:888`, HTTP Basic), `.49` a Reolink
(ONVIF on `:80`/`:8000`, HTTP Digest). All of them resolve a main stream fine.
They part company on `GetProfiles`:

```text
FOSCAM MCS2020 / C2   prof0 prof0_name 1920x1080  looks_like_sub=false
                      prof1 prof1_name  640x480  looks_like_sub=false
Reolink doorbell      000 Profile000_MainStream 2560x1920  looks_like_sub=false
                      001 Profile001_SubStream   640x480  looks_like_sub=true
```

`looks_like_sub` is a name match - `sub`, `second`, `low`, `small`, `stream2`,
`_2`. Reolink labels its second profile `…SubStream`, so it is recognised and
`GetStreamUri` returns the real `Preview_01_sub`. FOSCAM names its profiles
`prof0` / `prof1`, which carries no such hint, so no profile looked like a sub
stream, `sub_uri` stayed `None`, and `import_device` fell back to
`apply_sub_inference` - a URL guess that happens to be right here and would not
be for a camera whose scheme is not in the table.

**The fallback: the smaller profile is the sub.** `select_streams` now picks the
main as the largest profile and the sub as the smallest profile that names
itself like one; **when none does, the smallest genuinely smaller profile is
taken instead**, so the URI is fetched rather than guessed. It has to be
*smaller*, which keeps a device with several equally sized profiles from having
an arbitrary one labelled as its sub stream, and a single-profile device still
falls back to the URL inference as before. After the change the FOSCAMs answer
with a real sub stream:

```text
main_profile=Some("prof0") main_uri=Some("rtsp://192.168.27.40:88/videoMain")
sub_profile=Some("prof1")  sub_uri=Some("rtsp://192.168.27.40:88/videoSub")
```

The choice is a pure function of the profile list (`discovery::onvif::select_streams`),
so the cases are unit-tested without a device -
`falls_back_to_the_smaller_profile_when_no_name_says_sub` covers the FOSCAM
names, a named sub winning over the resolution fallback, one profile, and two
equally sized ones.

---

## 22. A supervised viewer keeps the wall up

*Landed 2026-10-13, in 1.4.12.*

**What landed.** A supervisor now sets `XGVIEW_SUPERVISED=1` on the child it
starts, and the viewer reads it once at start-up. Under that mark, `Back` on
the wall no longer ends the program — the wall is meant to stay up, and the
only way out is the exit button in the settings.

**Why a variable and not `--supervise`.** `--supervise` is not handed down to
the child, or the child would be a supervisor of itself, one process deeper,
for ever. A variable cannot turn the child into a supervisor: only the switch
does that, and the switch is filtered out. The variable is inherited, but the
child is a viewer and never looks for the switch, so the inheritance is inert.

**Why not the parent process.** The child could read its parent's command line
and find `--supervise` there — `/proc/<ppid>/cmdline` on Linux,
`NtQueryInformationProcess` on Windows, `libproc` on macOS. But the parent may
already be gone: a supervisor that crashed leaves the child reparented to init,
and the very moment the mark is most needed is the moment it cannot be read.
The process tree is also reshaped by `xgview-cli`, systemd and the kiosk
wrapper, so the parent is not reliably the supervisor. A variable is set once,
at the only point the relationship is certain, and asks nothing of the tree
after that.

**The exit button.** The system settings tab ends with an *exit* button and a
*reboot* button. Exit leaves at once; reboot restarts the machine behind a
confirmation window, and only where the process has the privilege to do it
(`SeShutdownPrivilege` on Windows, the `admin`/`wheel` group on macOS, root or
`systemctl` on Linux; Android has no reboot permission). Under a supervisor
the exit button is the only way out of the program — `Back` is held — which is
the point of the mark.

---

## 23. MSE: the same stream over a WebSocket, and the reason a channel decodes on the CPU

*Landed 2026-10-13, in the 1.4.x line.*

**What it is.** go2rtc can serve every stream it holds twice: as RTSP (the
restream, `rtsp://host:8554/<stream>`) and as **MSE** — fragmented MP4 pushed
over a WebSocket. Frigate's UI uses the second, and so does the viewer now,
which matters off the LAN: the RTSP port is often closed outside, while the web
port the WebSocket rides is not. The two endpoints differ by server:

```text
Frigate      ws(s)://<host>:8971/live/mse/api/ws?src=<stream>   (its own port)
go2rtc       ws(s)://<host>:1984/api/ws?src=<stream>            (its API port)
```

**The protocol.** The client opens the WebSocket, sends a JSON handshake naming
the codecs it takes, and then reads binary frames:

```text
-> {"type":"mse","value":"video/mp4; codecs=\"avc1.640029,hvc1.1.6.L153.B0\""}
<- {"type":"mse","value":"video/mp4; codecs=\"…\""}   (JSON reply, skipped)
<- <binary> ftyp+moov   init: codec config (SPS/PPS in avcC/hvcC)
<- <binary> moof+mdat   media: access units, AVCC/HVCC length-prefixed
```

`crates/monitor_core/src/mse.rs` parses the boxes (`moov`→`avcC`/`hvcC` for the
parameter sets and the picture size, `moof`/`trun`/`tfhd`/`tfdt` for the sample
table) and converts each AVCC/HVCC sample to Annex-B, so the decoders take it
unchanged. The playback session is `run_ws_session` in
`crates/monitor_core/src/pipeline/ws_session.rs`.

**Two servers, two logins.** The endpoints authenticate differently, and the
path is what tells them apart (`is_frigate_mse`): Frigate fronts its MSE stream
behind the same JWT as its REST API — Basic is rejected with 401, so
`frigate_ws_login` POSTs `/api/login` and carries the `frigate_token` cookie as
a Bearer header — while a standalone go2rtc answers its own `/api/ws` behind the
HTTP Basic account its `api:` section names. The connection, the credential and
the self-signed-certificate TLS (accepted, but with the handshake signatures
still verified) live in one `open_mse`, shared by the playback session and the
discovery probe that measures a stream over MSE. Each camera keeps the two
logins apart — the restream account on the RTSP address, the WebSocket login on
the MSE one.

**The plain-Baseline fix applies here too — this is the part that bit.** §7
covers why a channel can decode on the CPU over RTSP: a stream declaring plain
Baseline (`profile_idc` 66, `constraint_set1_flag` clear) matches no entry in
the Direct3D 11 / DXVA profile table, so the hwaccel is refused and libavcodec
falls back to software. That fix — `sps::constrain_baseline`, setting the one
flag — lived only in the RTSP session, and the MSE session was written
separately without it, so a camera that decoded on the GPU over RTSP fell to the
CPU over MSE. It is now one `BaselineFix` both sessions hold: the RTSP session
observes every access unit as before, and the MSE session observes the init
segment's parameter sets — where its sequence parameter set arrives, before they
are handed to the decoder, which is where `ff_get_format` reads the profile —
and every media sample after. Decided once per session; the flag is H.264's
alone, and the healthy majority of streams is never touched. It is announced at
`info` (`declaring the stream's baseline profile as constrained…`) because
decoding from bytes the camera did not send is not something to do quietly.

**One consequence for the import.** A Frigate camera is imported with **both**
addresses, and its main/sub pairing is measured by resolution over both at once
(`probe_resolution` and `probe_resolution_mse` raced together) — so a closed
RTSP port no longer costs a camera its sub stream. The protocol a camera is
*played* with is a separate choice (`ConnectionMode`: `Auto` prefers RTSP and
falls back to MSE, `Rtsp`/`Mse` force one), per camera, switched from the
Cameras tab. An imported camera's addresses are read-only in the edit form
(`imported`) until it is detached, so one half of a managed pair cannot be
edited out of step with the other.

---

## 24. The focus ring is the remote's cursor, and a press does not move it

*Landed 2026-10-14, in the 1.4.x line.*

**What egui does, and therefore what it does not.** A widget is given the
keyboard focus by the arrow and `Tab` walk at the end of a frame, by `Escape`
clearing it, or by an explicit `request_focus` - and by nothing else. A pointer
press does the opposite: a press outside the focused widget surrenders its focus
(`context.rs`, `pointer_pressed_elsewhere`) and a press inside one grants
nothing. The only widget in the library that takes the focus when it is clicked
is `TextEdit`, which needs the caret. "Clicking a button does not focus it" is
egui's default, not a rule of ours.

**The rule here.** The ring is the remote's cursor: it is what the arrows walk
from, and `Owner` - whether the keys belong to the wall or to the controls - is
decided by whether anything holds it. A press is an action, not a placement, so
it neither takes the ring nor hands it back. Capture is opted in only where a
control's own model depends on it: the tab strips, the reorder arrows, and any
text field.

**Where a press does move it, and why.** A panel hands the ring to itself once,
as it appears, whichever input opened it (`Handoff`): a modal that appears
without the ring is unreachable to a remote. The wall is the other way round - a
press on a tile moves the *tile* ring and gives the widget focus back, because a
control that holds it keeps the bars up and the wall keys would not come back.

**Handing it back.** Where a window remembers the button that opened it, it
records it only for a press that came from the keyboard or a remote
(`!response.clicked_by(PointerButton::Primary)`). A window opened with the
pointer closes and the ring stays where it was; the frame's anchor puts it back
when the panel behind is still open. Several places were written the other way
round and had to be corrected, which is §14's lesson again: the `Id` is shared
between uses, and so is the ring.

**A ring that is not ours to place: the file dialog.** It is drawn by a crate
inside an egui window of its own, and nothing in it is ever registered under a
scope here. The frame's cleanup - the one that lets a focus with no widget
behind it go, so the accessibility tree does not panic on it - would therefore
let the file name field's go on the very frame the dialog took it. Nothing
focused is then exactly what the crate's type-to-search reads as "the viewer is
typing at the list": a keystroke meant for the name becomes a search. The
cleanup is held back from it while it is up, the way `panel_anchor` and the
hand-offs are. Inside it the ring is the crate's, kept and given up by its own
rules - an arrow key breaks out of the field and into the list, by design.

**The ring stands only while the wall is being operated.** *Landed 2026-10-18,
in the 1.4.x line.* It used to be drawn whenever the bars were on screen, and
for the bars' idle time after they went; that is a cursor standing on a wall
nobody is watching it on, and on a fresh start it is one standing there before
the viewer has touched anything. The reading is now the viewer's own input:
`ring_seen: Option<Instant>` is armed by `ring_keys` (and by a click on a tile)
and the ring is drawn within `RING_IDLE` = 8 s of it, so it comes back with the
first key that walks it or a click on a tile, goes eight seconds later, and starts
out `None`, which is what keeps a fresh run's wall free of a cursor.

**What arms it is what can place it.** `ring_keys` - not the bars' reading, and not
"any input": a cursor is placed by a key that walks it (the arrows, Back, the F1/F2
that carry it into the bars, and Enter or Space **while the wall owns the keys** -
on a control they activate the control, which is how a remote presses a page
button) and by a click that lands on a tile, and by nothing else. The pointer's
other actions place nothing: a press alone is the start of a page turn, a release
is the tail of one already answered, a movement crosses the wall, a wheel scrolls
a body. **A page turn is never one of
them, whichever way it is made** - the page keys, the toolbar's page arrows and a
swipe all move the picture rather than the ring, and that is what makes the three
of them behave alike. **Anything that moves the wall's cursor while the viewer is
not aiming takes down a ring that is showing** - `ring_follows_cursor`, which
compares the page *and* the focused channel: a page turned re-places the focus
into the new page, a layout that shrinks under the focus re-places it the same way
(a 4x4's ninth channel is the third one in a 2x2), and switching a camera off
clamps it. The one frame it leaves alone is the one that aimed, since an arrow
walking off the edge of the wall turns the page itself and the ring follows it in.
A view change does re-place the focus as a side effect
(`normalize` keeps it on the visible page), but that is the page moving under the
cursor, not the viewer aiming at a tile - and aiming is the whole of what the ring
is for.

**Its clock is its own, and the bars meet it at the two ends of their life.** The
ring does not follow `chrome_idle_secs`: that is the viewer's setting for how long
the bars stand in full screen, and a cursor that faded with them would leave the
wall unaimed halfway through a press. `ring_standing` therefore reads the ring's
own ten seconds, and `ring_follows_bars` is all the bars do to it - arm it as they
appear, take it with them as they go, and leave it alone in between. **The state
it compares against has to be read as the frame begins, not where the bars are
drawn**: entering full screen takes them away in `handle_keys`, before anything
is drawn, so a `was` read at the drawing already reports them gone and the
transition is missed - which is how the ring came to stand on a picture with no
bars for ten seconds after F11.

**Why not a gate on `chrome.visible`.** Written that way first, and it does not
survive the wall: the wall's own keys are deliberately not a request for the bars
(`viewer_active` exists to keep them away - the bars take their height from the
wall), so in full screen, with the bars away and the viewer driving the wall with
the arrows, nothing can bring them back. A ring drawn only while they were up was
therefore never drawn at all in the one case the ring exists for. The connection
has to be the two transitions, not the state.


## 25. Two activities, so the wall comes up already turned

*Landed 2026-10-16, in the 1.4.51 line.*

**The problem.** Android fixes an activity's window orientation from the
manifest's `android:screenOrientation` at creation time - before `onCreate`,
before any code runs. Whatever the manifest says is what the first frame is
drawn into. Calling `setRequestedOrientation` from `onCreate` changes it
afterwards, and the change is visible: the wall comes up one way and turns
to the other. A remembered portrait started landscape and rotated; a
remembered landscape, under `unspecified`, started portrait (the phone's
natural direction) and rotated. No single manifest value avoids both,
because the manifest is static and the preference is not.

**The fix.** A transparent `LauncherActivity` is the entry point. It reads
`xgvconfig.json` - the same file the native side will read a moment later -
and starts the matching fixed-orientation activity: `MainActivity`
(`userLandscape`) or `MainActivityPortrait` (`userPortrait`), then finishes.
The window the native thread draws into was created with the right
orientation from the manifest, so there is no rotation to see.

**Why two classes, not an alias.** `activity-alias` does not support
`android:screenOrientation` - only `<activity>` does. `MainActivityPortrait`
is an empty subclass of `MainActivity`; the `private static native` methods
are declared on `MainActivity` and resolved through that class by JNI, so
the subclass needs no declarations of its own. `instance` is
`static volatile MainActivity`, and a `MainActivityPortrait` is a
`MainActivity` by inheritance, so the static callbacks the native side
finds through `FindClass("com/xhbl/xgview/MainActivity")` keep working
unchanged.

**What the launcher does not do.** It does not load the native library or
start the native thread - that is `MainActivity.onCreate`'s job, via
`NativeActivity.super.onCreate()`. It does not decide the backend
(`applyVulkanGate` stays on `MainActivity`, before `super.onCreate` there).
It does not handle orientation changes at runtime - those still go through
`setRequestedOrientation` on the current activity, which works fine once
the wall is up. The launcher only runs on cold start; the boot receiver's
`getLaunchIntentForPackage` finds it through the `LAUNCHER` category it
carries in the manifest.

**A launcher that reads the wrong name.** It reads the remembered orientation
out of the same file the native side writes. When the configuration files were
renamed (§28), the name was changed in Rust and in the launcher's comment but
not in the launcher's own `File` - it still looked for `config.json`, found
nothing, and answered "landscape" every time. The two-activity scheme worked;
what it was reading simply was not there. A name that appears in Java and in
Rust is a name that has to be changed in both.


## 26. Upright is a second wall, not the first one turned

*Landed 2026-10-16, in the 1.4.x line.*

**Why a second layout set.** A 16:9 wall on a phone held upright is four thin
strips with the picture shrunk into the middle of each. Landscape grids divide
the width; a phone stood up wants rows. So the portrait layouts are their own
set - `1x1`, `1x2`, `1x3`, `1x4`, one column - and they are kept out of
`GridLayout::ALL` entirely (`GridLayout::PORTRAIT` is a list of its own).
Anything that walks `ALL` - the density cycle, the layout picker, the digit
keys for landscape - would otherwise step into a one-column grid it cannot
draw sensibly in a wide window, and the surest way to keep them apart is to
never put them in the same list. The wall switches sets when the orientation
changes; in portrait the digit keys `1`-`4` pick the stacked grids directly.

**The state, doubled.** Turning the device to look at the same cameras another
way must not throw away the way you had them the first time, so the two
orientations keep their arrangement separately: a group holds a `layout` and a
`portrait_layout`, a camera holds an `aspect` and a `portrait_aspect`, and the
orientation itself is `android_orientation`. `set_orientation` parks the grid
being left through `sync()` before loading the one being entered, so neither
overwrites the other. Page and focus stay shared and are clamped to whatever
grid is now in force - a page number means "the second screenful", and both
ways of stacking have a second screenful.

**Where it is offered.** Only where the device can plausibly stand upright:
a touchscreen, and not a television (`android::supports_portrait`). Without
that the orientation button is not drawn at all, and `F1` is likewise inert
while upright - a room without a touchscreen has no reason to be vertical, and
offering the toggle there would only be a way to get into a layout with no way
out. The setting panel and the layout picker are landscape constructs and are
closed on the way in rather than removed from portrait.

**What turns with it.** The OSD rotates a quarter turn with the picture, but
only where it would otherwise be unreadable: portrait *and* zoomed, which is
the single-camera full-screen view, where the video itself is turned to fill a
tall window. On a grid tile the text stays level and is simply re-laid for a
narrower box. The camera's `portrait_aspect` is what lets a 16:9 sensor be
letterboxed the other way round when the tile is tall, and it is chosen per
camera through a picker of its own - the same crossing of the wall's cells
against the file's cameras as everywhere else (§29).


## 27. A corner that holds a stack: the combined OSD slots

*Landed 2026-10-16, in the 1.4.x line.*

**The problem.** A tile's corner showed one thing. `Detail`, the item that
stacked several - codec, rate, size - had been added for exactly this, and it
was one fixed stack in one label. A second corner wanted the same idea with
different contents, and there was no second one to have.

**Four slots, one variant each.** `Detail` became `Combined1` and three
siblings join it: `Combined1`-`Combined4`, each standing for a list of atomic
items the viewer picked. The old name is kept as a `serde` alias on
`Combined1`, because the enum is written by variant name and a configuration
saved as `Detail` has to keep opening - an unknown variant would take the
whole document, cameras included, down with it (`from_json` refuses the lot).
`OsdItem` is now thirteen: `Off`, the seven single items, `DateTime`, and the
four slots. `DateTime` is new as well, a `yyyy-mm-dd hh:mm:ss` clock, and it is
atomic like the rest.

**What a slot may hold.** `OsdItem::ATOMIC` is the eight items that can sit
*inside* a slot - the combined variants are deliberately not in it, so a slot
cannot hold a slot. The lists live in `combined_info`, four `Vec<OsdItem>`,
slot 1 defaulting to `[Codec, Fps, Format]` - the old `Detail` stack, so an
upgraded configuration shows what it used to.

**Why the settings button skips empty ones.** A corner is walked through by a
single cycle button, and `cycle_options` builds its list from the slots that
are not empty. A slot the viewer has never filled is not offered, so the
button cannot come to rest on a corner that shows nothing - an item that
exists only to be blank is a step the viewer has to walk past every time.


## 28. Sealing a configuration: arithmetic, not memory

*Landed 2026-10-16, in the 1.4.x line.*

**Why the old scheme had to go.** The exported copy was an [age](https://age-encryption.org)
file behind a passphrase, and age's scrypt stretch is memory-hard by design:
every attempt asks for a large fixed slice of memory before it can even fail.
That is deliberate - it is what makes an offline guess expensive - but it is
memory the smallest machines simply do not have to spare, and a television box
asked for it does not run slow so much as grind: a swap storm, with the wall
stopped while it swaps. An export that hangs the viewer is not an export.

**What replaced it.** PBKDF2-HMAC-SHA256, two hundred thousand rounds, over
the passphrase, and the key it yields put over the document by
XChaCha20-Poly1305. PBKDF2 is arithmetic and a hash of state - it asks for no
memory to speak of, which is exactly what the smallest machine can afford; the
cost in guesses-per-second is what is given up, and the round count is written
into the document so raising it later leaves what is already out there
readable. The 24-byte nonce is what makes a fresh random one safe with no
counter behind it, and it is why `XChaCha20` rather than the 12-byte
`ChaCha20` of the same crate.

**The format.** `xgv-seal/v1:` then base64 of the frame - the round count as
four big-endian bytes, a fresh 16-byte salt, the 24-byte nonce, then the
ciphertext with its Poly1305 tag. Nothing in the frame is trusted before the
key exists: it is read before the passphrase is stretched, so every length it
names is checked, and a round count of zero or above `MAX_ROUNDS` is refused
there and then. Four million rounds is not a number this program writes; a
document asking for it is asking for an attempt that outlasts the viewer, and
reading it is not a way to find out whether the passphrase was right.

**On a thread of its own.** Two hundred thousand rounds is hundreds of
milliseconds, and the render loop has a wall to draw; `spawn_seal` and
`spawn_open` hand the document and the passphrase to a thread of their own and
`poll_sealing` takes what comes back on a later frame. A wrong passphrase and
a damaged file come back as the one answer they are - the authentication
refusing - because nothing distinguishes them that does not amount to
weakening it.

**The names.** The stored file is `xgvconfig.json` and a travelling copy is
`xgvconfig.seal`; both carry the application's name so a stray one is
identifiable as this program's. The rename is what found the launcher reading
the old name (§25). Only the clear JSON is read on import - a document sealed
by an earlier version is not recognised and not migrated, and the two forms
are not interchangeable.


## 29. A channel index is a place on the wall, not a place in the file

*Landed 2026-10-16, in the 1.4.x line.*

**The shape of the confusion.** `AppConfig::active_cameras()` returns the
enabled cameras of the active group, cloned out as a list. Everything above it
- the scheduler's channel indices, the cells a page hands out, the number a
dialog numbers its rows by - counts positions *in that list*. The file's
`cameras` array is indexed by *slot*: the position an entry occupies among all
cameras, disabled ones and other groups included. The two numbers agree only
while the wall is on the first group and nothing before the camera in question
is disabled. They are the same integer type, they are frequently both `0`, and
they are not the same thing.

**Where it showed.** The portrait aspect picker took `grid::page_cells()`'s
cell index, which is a wall position, and read `config.cameras[cell]` with it.
On the built-in group with nothing disabled that is the right entry, so the
bug hid: the dialog listed the built-in group's cameras and the group in
front of the viewer looked like the one being ignored. On a later group, or
behind a disabled camera, it edited the wrong camera's aspect.

**The crossing, named.** `AppConfig::active_slots()` returns where those
cameras sit in the file, in the same order, and it is the one place the two
numberings are converted. A dialog that turns a wall position back into an
entry goes through it - `cameras_list` had always done so, the picker had not.
The regression test pins the case that hid the bug: a disabled camera between
two enabled ones, on the first group, where the two numberings disagree most
quietly.


## 30. Pushing the magnified picture in: a window, not a second stream

*Landed 2026-10-18, in the 1.4.x line.*

**What it is.** The magnified viewport is one camera filling the screen, and
reading a detail off it means showing *less* of that picture over the same area.
So the tile shows a **window** onto the source, and shows that window whole:
`PictureZoom` is the window's scale and its centre in the picture's own
coordinates, `grid.rs` turns it into the source rectangle the tile samples, and
everything else - the decoding, the streams, the layout, the letterboxing that
placed the picture in the tile - carries on untouched. The scale is therefore a
measure of what is *not* being shown, and pushing in costs one texture lookup
rather than a reconnect. That is what makes this worth having at all: the
magnified view is already pulling the main stream, so the detail the viewer came
for is already in the texture.

**Two ways to draw a window.** The plain canvas hands the window to
`painter.image` as its uv rectangle. The turned canvas - which is what the upright
magnified view draws with - samples four corners through a mesh of its own, and
the window there has to be turned with the picture: what is further down the
picture lies further along the texture, and what is further left lies further
down it. The whole window is exactly the four literals that canvas was written
with, which is how a picture nobody has pushed in is drawn as it always was
(`a_turned_window_is_sampled_where_the_picture_puts_it`).

**What egui does with a second finger, and why the drag had to be taken away.**
`egui-winit` names the first touch the mouse pointer and pushes each finger as its
own `Event::Touch`, so a pinch arrives twice over: as the fingers, which is
`InputState::multi_touch()`, and as a pointer being dragged across the picture.
Both are wanted - the drag is how the picture is moved - but never both at once.
A drag with two fingers down would step the magnified viewport to the next channel
under them, and a drag *after* the picture has been pushed in is the picture
moving rather than the channel changing. `draw_grid` therefore drops what the tile
reports as a drag in both of those cases and reads the pointer's own movement
instead - `pointer.delta()`, and only from a press whose `press_origin` is on the
wall, so a drag that began on a bar stays the bar's. The channel after this one is
still reached from the toolbar's arrows or the page keys, which step a magnified
viewport already.

**Two things about the reading itself.** `MultiTouchInfo::zoom_delta` is a
per-frame ratio and not a total, so the frames are multiplied in; and the first
frame of a gesture measures nothing, because `TouchState` forgets the previous
values when the number of fingers changes and takes the current one for both - so
the ratio there is exactly 1 and the window stays where it is. The aim is
`center_pos`, the fingers' middle, which is what the picture is pushed in about:
the frame after a gesture in which the fingers merely moved leaves the window
exactly where it was. A trackpad has no fingers to count and sends zoom events
instead - a mouse's ctrl-wheel arrives as the same factor - aimed at the pointer.

**When the window is given up.** It belongs to the viewport rather than to the
channel, and a viewport is a new one every time: magnifying, stepping to the next
channel and coming back to the grid each set `PictureZoom::FULL`, because part of
one picture means nothing on the next. The ends are the picture's own - the scale
never goes below whole, never past `PICTURE_ZOOM_MAX` (eight, which is where a sub
stream stops being a picture), and the window never leaves the picture, because
there is nothing outside it to show. The ring is left out of all of it: a pan
moves neither the page nor the focus, so `ring_follows_cursor` has nothing to take
down, and neither a pinch nor a drag is an aim (§24).

**The mouse, and the wheel that is a scroll.** egui reads a wheel as a scroll
unless it is turned with `options.zoom_modifier` (`input_state`:
`is_zoom = modifiers.matches_any(options.zoom_modifier)`), which is right
everywhere except here: the magnified viewport is the one place in the interface
with nothing to scroll. So the plain wheel is read on its own, and the factor is
egui's own - its `scroll_zoom_speed` over the delta it has *already smoothed* -
which is what makes a plain wheel and a ctrl-wheel zoom by the same amount per
notch: the smoothing splits one notch over several frames, and the factors
multiply, so the pieces compose to exactly the total. It is read only while the
pointer is over the wall, so a wheel the settings body scrolls with stays the
body's, and one turned with `Modifiers::COMMAND` is left to `zoom_delta()`, which
`pinch_frame` already folds in. Reading it is passive: nothing is taken out of the
queue, and a `ScrollArea` that consumed the delta has already zeroed the field.

**A zoom is not a request for the bars.** `wall_event` answered everything it did
not name with "the viewer is here, and asks for the bars" - true of a wheel while
a wheel did nothing on the wall, and wrong the moment it pushed the picture in: in
full screen, zooming brought the bars back over the picture, which is the one
thing a viewer pushing in to read a number plate did not ask for. The wheel and a
trackpad's `Event::Zoom` are now answered the way the wall's own keys and a swipe
are - **not** a request for the bars - so the bars keep their own clock while the
picture is being read. With the focus off the wall the whole of `any_input`
answers instead, and there a wheel is scrolling something, so it still counts
(§24).

**Not to be confused with the pinch that is not here.** A pinch on the *grid* -
two fingers over a tile to magnify it - was written first and taken out again:
magnifying is what the double press is for, and the gesture the viewer wanted in
the magnified view was this one.


## 31. A turn handled in place: the surface Android 8.x leaves behind, and the notch under it

*OPPO PBAM00 (Snapdragon 450, Adreno 506), Android 8.1 / API 27 — 2026-10-19.*

Two faults on the same generation of Android, both about the window a
`NativeActivity` is given. One is a turn that leaves the renderer drawing into
the old surface; the other is a notch the window covers and the UI does not keep
out of. They were fixed together in 1.4.82 and 1.4.83.

**The turn is handled in place, and Android 8.x forgets to say so.** The manifest
lists `orientation` and `screenSize` among the activity's configuration changes,
because the native side owns a winit event loop and cannot have a second one;
`setRequestedOrientation` turns the existing activity instead of recreating it.
That part is deliberate (§25). What the older platform does *not* do is raise
`onNativeWindowResized`: logcat shows only `ContentRectChanged`, which winit
answers with `TODO: find a way to notify application of content rect change` and
nothing else. So no `WindowEvent::Resized` is sent, eframe never calls
`Painter::on_window_resized`, and the swapchain keeps its old extent.

**The geometry gives it away.** SurfaceFlinger had the layer at `size=(1520,720)`
- the window the turn produced - with the application's buffers still at
`activeBuffer=[720x1520]`. `wgpu` sets the buffer geometry once, when it creates
the surface (`ANativeWindow_setBuffersGeometry(window, 0, 0, format)`, meaning
"the window's size"), and winit reads that geometry back through
`ANativeWindow_getWidth()` as the window size. On this generation nothing moves
it again, so even the size winit would report is the old one. Pausing and
resuming the activity - which destroys and recreates the native window - made
the picture return at once, which is what separated a stale surface from a
broken renderer.

**The fix is to make the platform compare again.** From
`MainActivity.onConfigurationChanged`, a one-shot `OnGlobalLayoutListener` waits
for the first layout whose shape matches the new display (a quick second turn
replaces the pending listener). Then `monitor_gui::android::set_window_geometry`
moves the buffer geometry to the display size, and the activity calls its own
`surfaceChanged` with the same figures. The framework's
`onSurfaceChanged_native` compares the window's dimensions with the ones it
remembered and raises `onNativeWindowResized`; winit turns that into `Resized`;
eframe rebuilds the swapchain. The log line is:

```text
native surface resized to 1520x720
```

The whole path is gated to `SDK_INT < P`. Android 9 and newer send the resize
themselves, as the device tests below show; on those releases the activity
returns before registering the listener.

**The notch was a second, unrelated hole.** With the status bar hidden the
activity reported `top = 0` for every edge, because only the navigation bar had
ever been reserved for. But the notch is still part of the window on Android
8.x: OPPO publishes it as `ro.oppo.screen.heteromorphism=229,0:492,53`, and the
window's `stable` inset was `[0,53][0,96]` - 53px of notch and status bar above,
96px of navigation bar below. The portrait toolbar was drawn in those 53px.

The fix reads the vendor's cutout on releases without `DisplayCutout`, caches
the vendor test, and takes the thickness from the OPPO rectangle (its height;
the stable top inset is the fallback for Xiaomi's and Huawei's properties, which
carry no usable size). Upright it is a top inset. On its side the notch is on a
narrow edge, so the same thickness becomes a side inset: `Display.getRotation()`
is `ROTATION_90` when the device has been turned 90° counter-clockwise (the top
edge on the left, as that call's own documentation defines it), and
`ROTATION_270` when it has been turned the other way. The side is added even in
immersive mode - a control under the notch cannot be used - while the navigation
bar's own strip stays tied to the setting. A device with none of the properties
keeps a zero inset.

A 180-degree portrait turn changes no configuration at all - the orientation
stays portrait - so a `DisplayManager` listener re-measures the insets when the
display changes, and the same thickness moves to the bottom. That path is kept
even though this OPPO never takes it: its sensor policy stops at 0/90/270 (an
explicit `reversePortrait` renders correctly, but the app does not force one).
A device that does hand the wall a 180-degree turn gets a clear bottom edge
instead of a notch across the status bar.

**Later releases already do both.** Measured, not assumed:

| device | system | what it does |
| --- | --- | --- |
| OPPO PBAM00 | 8.1 / API 27, Adreno 506 | rotation black before 1.4.82; notch 53px in portrait, and on the left in the landscape that was tested, after 1.4.83 |
| vivo X21UD A | 9 / API 28, Adreno 512 | rotation fine with no workaround; the window already starts 84px down in portrait and 65px in from the left in landscape, and the cutout's insets relative to the window are `Rect(0, 0 - 0, 0)` - the system moved the window below the notch |
| HUAWEI VTR-AL00 (P10) | 9 / API 28, Mali-G71 | no notch; rotation fine with the workaround skipped, so the 8.x fault is the platform's, not GL's |
| Samsung SM-S711U1 | 16 / API 36, Adreno 730 | punch-hole; window kept clear of it by the system; unchanged by this work |
| Mi Pad 4 | 8.1 / API 27, Adreno 512 | no notch; the rotation workaround applies, the notch inset is zero. **Not yet re-tested on the device** |

That is why no `DisplayCutout` code was added for API 28 and newer: on the
vivo the window is already inset, and adding the cutout's safe inset on top
would leave a second, empty band.

**Left open.** The reverse landscape on the OPPO was not exercised remotely -
the shell there has no `WRITE_SETTINGS`, so `user_rotation` cannot be set; the
`ROTATION_270` side is derived from the platform's definition and needs one
manual turn. On Xiaomi and Huawei 8.x devices the notch thickness falls back to
the stable top inset, which some of them report as zero in landscape; a side
band there is unproven. And a later OEM that lets a fullscreen window cover its
cutout would need the official cutout inset after all, guarded against a window
the system has already moved.

*One crash seen once on the OPPO, while this was being tested: a `SIGSEGV` in
`libGLESv2_adreno.so`, `EsxContext::GlPushDebugGroup` calling `strlcpy`, during a
start with ten channels. It did not reproduce on relaunch, and nothing in the
inset or resize paths points at it.*

## 32. The magnified viewport's bar: a strip of the interface's own buttons

*All platforms — 2026-10-19, 1.4.85–1.4.87; egui's own buttons, 2026-10-25.*

**What it is.** A small strip of controls drawn inside the magnified viewport:
the picture fit, a sound switch, and (from 1.5) the microphone. It is not a
panel and not a window; it is part of the wall's own picture, for the few things
a viewer wants while reading a detail - the shape of the picture, whether it is
heard, and whether they are talking to it - without leaving the magnification or
waking the chrome.

**Where it lives.** In the *picture's* frame, mapped onto the screen the way the
picture is: a quarter turn clockwise for a portrait wall's landscape stream, so
the strip turns with the picture and its words come out upright to the viewer.
The strip keeps 24 points from the picture edge and is centred along the edge's
whole length; its thickness is 56 and its controls are 44 deep. It used to have
activation bands - the depth the wall's own bars occupy, so the press that
summoned them summoned it - and those are gone: it is put up by a tap, wherever
on the picture the tap lands.

**Who answers it.** Since 1.5 the strip is a row of egui's own buttons -
`icons::button_in`, a button placed where the picture puts it rather than one
egui lays out - registered with the navigation layer under a scope of its own
(`tile-bar-row`, or `tile-bar-column` once the picture is turned). Only the
glyphs are drawn by hand, the same bargain the toolbar's icon buttons make. That
is what makes the bar behave like the rest of the interface for free: a press
lights the control it went down on, from the press and not the release (egui's
`widgets.active`), the ring is the focus the arrows walk, and the confirm key is
egui's own click on whatever has that focus. Until then the strip was answered
from the wall's painter and the tile's `Response`, with `Bar::armed` tracking a
cursor by hand, and the viewer saw a strip that looked like the bars and
behaved unlike them: a press that lit nothing until the finger came up, a ring
that could not be walked, a focus that was not egui's at all. Using it is also
not a request for the wall's bars - `viewer_active` answers false while the remote
is in it, where the focus being on a control would otherwise hold the bars
woken - so a press on a control cannot slide the chrome back over the picture it
belongs to.

**The seat.** The bar opens on a *seat*: a focusable, invisible, non-interactive
widget laid at the strip's first point - the trick the portrait fit picker uses
for its hint. It draws nothing and answers nothing, and it is a focus target
rather than a stop of the walk: it is not registered with the navigation layer,
so no arrow can walk back onto it, and `handle_keys` maps the first arrow off it
onto the first control (the handset while a call is up). A confirm key on the
seat is therefore spent, which is the rule the ring follows everywhere - it is
the arrows' cursor, and a bar nobody has walked carries none.

**Opened at the bottom.** The confirm key, and a tap, bring the strip up along the
bottom edge: neither is pointing at an edge, and the status side is where a strip
of controls is expected. `Bar::dock` still names the side - the side a bar is
drawn on is a property of the picture's frame, and the turned picture puts it
down the screen's side.

**Where it stands by default.** Upright and not turned, the strip is up from the
moment the picture is magnified and stays: `tile_bar_pinned` answers the state and
`settle_tile_bar` is what a change of picture consults - a magnification, a
channel step, the quarter turn - so turning the picture takes the strip with it
and turning back brings it again. The clock is kept up by the pin rather than
stopped, which is what keeps a call's handset up for the same reason. Turned, or
in landscape, the picture is asked for the strip: it fills the screen and a strip
along its side would be in the way. A bar that is already up - the upright default
or one a tap put there - is entered with the confirm key, which puts the focus on
its seat so the ring stays off until an arrow walks it. Until it is entered the
keys are still the wall's: the arrows step the channel, and Up and Down walk off
to the wall's own bars - a strip that is merely up is not the remote's surface
yet, which is what `bar_owns_keys` asks in `handle_keys`.

**The clock and the way out.** Eight seconds after the last operation on it, or
as soon as the picture is stepped, panned, or the wall is given to something
else, the strip goes. Every key it answers counts as an operation, not only the
presses - the early `return` of the controls branch used to leave the bar's clock
counting from the opening, so a viewer walking it saw it vanish mid-walk. `Back`
takes it down and the magnification after it, which means `Back` is the bar's
before it is the panels': the controls branch hands the focus back to the wall
and hides the strip, and the next press is the wall's. A tap on the picture
closes it; a tap on the strip itself (the padding included) does not, so aiming
at a control cannot dismiss it by grazing the strip. The 300 ms guard after
opening keeps the second tap of the double press that opened it from pressing a
control or shutting it.

**The tap.** One rule for the pointer, both ways: the strip is put up by a tap
and put away by one. A tap is a press that came up quickly - 0.3 s, well inside
the 0.8 s egui gives a click - stayed where it went down (4 points, tighter than
egui's own 6), and was the only finger on the glass. Everything else the pointer
can do over the picture is the picture's: a press that lingered is a thumb left
on the glass and does nothing, a drag that does not turn the page pans or does
nothing and leaves the strip standing, a pinch or a wheel pushes the picture in
and leaves it standing too. Only two things take it away besides a tap: the
picture changing - a page or a channel step, the magnification ending - and the
wall being given to something else. The earliest version of this closed the strip
on any click egui reported, which a slow touch and a finger that slid by a few
points both produce; the bands it used to be opened from are what the tap
replaced.

**A double press is still the way back to the grid**, and it is what makes the
tap a question with two answers. The first press of a double press is a tap, so a
tap that opened the strip would put it on screen for a moment on the way to the
grid - and a strip that was already up would be put away and asked for again.
The ask is therefore held: a tap stores when the strip may go up - immediately
plus egui's own double-click delay - and the frame that reaches that time is the
one that puts it up, unless the second press arrived first and dropped it. The
close has no such ambiguity and stays immediate: while the strip is up, a tap
puts it away, and a double press puts it away and then goes back to the grid. The
cost is the delay on opening a strip by touch - 0.3 s, the same window the
double press itself is measured in, and the same one egui makes any other
double-clickable control wait.

**The ring and the press.** A press lights the control under the pointer for as
long as it is held, and nothing after it: that is egui's `widgets.active`, the
same look the buttons of the bars give a press. The ring is the focus, so only an
arrow puts it on a control and only an arrow moves it; a touch never does. A call
started by the remote keeps the ring: the microphone it was on has become the
handset, so the focus is moved into that control rather than being lost with the
old one - the press that started the call from the keyboard is the press that can
end it. A focus that no longer names a control of the bar goes back to the seat.

**Turning the glyphs.** The portraits' bar carries its icons turned with the
picture, and a turned rectangle has to be built from its two corners rather than
from a minimum and a maximum: a quarter turn swaps the direction of both axes, so
the corner that was the icon's top-left is the screen's top-right and
`Rect::from_min_max` produced an inverted, empty rectangle. That is how the
microphone lost its capsule (the head, the part that was a rectangle) and the
picture fit its outer frame, while the strokes that draw the yoke, the stand and
the corner ticks came out whole. `icons::unit_rect` builds them with
`Rect::from_two_pos` now, and a test holds the turned capsule to a positive size
inside its square.


**The strip.** Every control is a square the depth of the strip, its glyph 22
points, drawn from the icon set and turned with the picture: the frame with the
arrows is the picture fit, the speaker is sound, the microphone is talk-back, and
a call replaces all three with the red handset. There used to be a word for the
fit, measured in monospace 14 and bounded to 56..96 points; the icon took its
place, so the width a control asks for is no longer a question and
`Control::Text` went with it.

**Where the fit says what it became.** An icon cannot name the fit it moved to,
so the strip says it in a toast in the middle of the screen - `原始`, `拉伸`,
`16:9` and the rest, through the same language-pack keys - while the corner OSD
keeps naming it on the picture. It is the one toast placed at the centre rather
than above the status bar: the news belongs to the picture the viewer is looking
at, not to a channel. `Toast::center` carries that difference, and the label is
drawn with `TextWrapMode::Extend` - an `Area` starts with no width of its own and
a wrapped label stacked a two-character fit name one character per line.

**The fits.** The wall dresses a tile with `aspect` in landscape and
`portrait_aspect` upright - two choices, per camera, chosen by orientation. The
magnified viewport is neither: a camera carries `zoom_aspect`, absent until the
strip's picture-fit control writes it, and `Original` (the camera's own ratio)
until then. `tile_aspect` is the one place that chooses: magnified it reads
`zoom_aspect`, otherwise the orientation's wall fit. The settings panel and the
portrait aspect picker write the wall's pair; only the strip writes the
viewport's. A configuration written before the field existed reads it as absent,
so a camera's first magnification is its own ratio.

**The quarter turn.** Upright, the magnified picture used to be turned a quarter
turn to fill the screen - which is what a landscape stream needs on a phone held
the right way up, and what many viewers do not want, because a camera that sees
the world sideways then has to be read sideways too. It is drawn as the camera
sends it now, letterboxed, and the strip's first control turns it when the
viewer wants the screen filled: `zoom_rotate`, one answer for the whole
configuration - the viewer who wants an upright screen filled wants it filled for
whatever they step to next, and a letterbox is not a property of a camera. It is
absent - not turned - until the control is pressed, and the control is only there
upright, where there is a screen to fill; a landscape wall never turns a picture.
Everything the strip does follows the answer: the ring, the layout and the
activation bands are read in the picture's frame, so a turned picture carries a
strip down the screen's side and an upright one a strip across its bottom, and
the arrow that walks the strip is the one pointing along it. The glyph is
`Icon::Rotate`: an arc most of the way round with a head on its end, and the
picture's frame in the middle.

**Two faults found on the way.** The hidden bars leave two invisible `Area`s over
their bands (`xgview-toolbar-band` and `xgview-status-band`) whose job is to keep
the summoning press off the tile. Magnified, that is exactly the press the strip
needs, and in landscape the two coincide - which is why the strip opened in
portrait (where the band is at the side) and not in landscape. The overlays are
now skipped while the viewport is magnified. The other: the strip was laid out
before the press with the *old* dock, so the frame that opened it painted at the
old edge and the next frame jumped to the new one. It is laid out again after the
press, with the dock and the measured label it has now, so the opening frame is
already in place.

**Left open.** The clock is still a flat eight seconds for every control; a call
suspends it because the handset is the way out and must not leave. The centred
toast is also used only by the fit so far - the other news has stayed where it
was, above the status bar.

## 33. One damaged length, every picture after it: why a camera can be pulled over UDP

*Landed 2026-10-01, in the 1.2.x line.*

**The default, and what it buys.** RTSP is pulled over TCP with interleaved
framing unless that camera says otherwise. One connection then carries the
control exchange, the RTP and the RTCP: it crosses a firewall that would have to
be opened twice for UDP, and it loses nothing - TCP retransmits whatever the wire
drops and hands the bytes over in order. A gap in the RTP sequence numbers over
TCP therefore says the *sender* skipped those packets; it is never the network.
Our gap counter is computed on the UDP path alone, where reordering and
duplication have to be written off (§16). `SETUP` asks for `interleaved=0-1` and
takes whatever pair the answer names, because a server is allowed to frame the
video on channels of its own choosing (§20).

**What went wrong, and whose end it was.** A Synology Surveillance Station's
high-resolution restream, pulled over the interleaved transport, came up and
stayed up - the session was healthy and packets kept arriving - while the
pictures were wrong. The shape of that matters: **nothing was lost in transit.**
TCP retransmits and delivers in order, so whatever the wall did not get to draw
was either never written by the relay or written in a shape the client could not
use - a packet the relay's own queue let go, or an interleaved length that did
not match the payload behind it. Both ends are the source's, and from the wall
they look alike: pictures missing, while every counter that measures the
connection stays healthy. The recorded note in `RtspTransport` names the second;
either way, the differential is what places the fault - the same stream over UDP
was intact, and switching that one camera's transport, with nothing else
changed, cleared it, while the depacketizer, the session deadline and the retry
schedule are shared by both paths. So the only variable left is the source's own
framing and send queue - not our client, and not the LAN between them. The box
here is a **relay in front of the cameras rather than a camera**, which is where
the search has to go when it comes back: a Surveillance Station restream is
software re-serving streams it did not encode.

**Why a mangled interleaved packet is not one lost packet.** Interleaved framing
is four bytes of header - `$`, a channel, and a two-byte big-endian length -
followed by exactly that many bytes, and there is no resynchronisation inside
the stream. A length that is wrong by even one byte moves the start of the frame
after it, and from there every frame is read from the wrong offset:
`read_packet` either reads up to 64 KiB of payload (the two-byte length
caps it) or takes
payload for header until the next `$` happens to line up. So one damaged byte
costs every picture after it, not one. A datagram is different: it arrives whole
or not at all, so a packet the network loses costs that packet alone, its
sequence number announces the gap, and the next datagram is still read from
where it begins. That is the whole trade - order and a firewall-proof path,
against a framing that a middlebox can shift under every picture that follows.

**A sequence gap would be a different source-side fault.** If the RTP numbers
themselves skip, TCP delivers that gap faithfully - the sender dropped those
packets, its send queue having overflowed or its real-time policy choosing a
skipped frame over a late one - and that is still not transport loss. The fix is
not the same either: UDP removes the relay's framing work, not its dropping
policy, so a stream that gaps for this reason may gap either way. The two are
worth telling apart before reaching for the switch - a gap in the sequence
numbers belongs to the sender, a picture the client cannot parse belongs to the
framing - and the recorded case here is the second.

**Why this is a setting and not a fallback.** The fallback of §16 runs one way,
UDP to TCP, and only for a handshake that is refused or goes silent: there the
session never came up, which is something the client can see. Here it comes up
and runs, and the damage exists only in the picture - no counter we keep can
tell "the source shifts the framing" from "this camera produces torn pictures"
without somebody watching. So the transport is chosen per camera and stored in
the configuration beside its address (`RtspTransport`, `toggled()` from the row's
`TCP` / `UDP` button), and it is offered only where there is an RTSP address to
pull; an MSE camera has one transport and nothing to switch.

**What UDP costs, and where it lives.** `setup_udp` binds a consecutive pair of
local ports and names them in `client_port`, then sends to the `server_port` the
answer returns; the RTP socket asks for a 4 MB receive buffer, because a
sixteen-channel wall arrives in bursts, and the RTCP socket is drained so its
reports do not pile up in the kernel. Only RTP reaches the caller. A reordered
datagram is written off as lost rather than held for its neighbours (§16), and
RTCP's lost and jitter fields start carrying the real numbers, which is what a
camera that adapts to receiver reports needs to hear. The two paths share
everything else, so a camera that runs better one way can be moved without
anything else about it changing.

## 34. Talking back: the track is offered only when the session asks, and go2rtc asks its first request

*Landed 2026-10-24, in the 1.5 line.*

**The back channel is one more media in the same SDP.** A camera that accepts
ONVIF Profile T audio from the client lists an audio track with `a=sendonly` -
the client sends, the camera receives - and a control of its own: `audioback` on
a camera, `trackID=N` behind go2rtc, which publishes it as
`media=audio,sendonly,codec=PCMU/8000`. The session negotiates it the way it
negotiates the video: `SETUP` that control with an interleaved pair, take the
pair the answer names (§20), and write RTP to that channel. The video path is
untouched, and a session that gets no such track simply has no talk-back. Only
the magnified session asks for one, because a camera may allow a single
back-channel client and the grid's sessions must not take it.

**The `Require` header works on a camera and not on go2rtc.** A client indicates
the capability with `Require: www.onvif.org/ver20/backchannel`, which is what a
camera that implements Profile T answers with the track. Against the go2rtc
restream it changes nothing: the track appears only when the stream URL carries
`backchannel=1` - the same stream whose `producers[].medias` already read
`audio, sendonly` - so a probe that only sets the header concludes there is no
back channel where there is one.

**Where go2rtc reads that query is the trap.** `internal/rtsp/rtsp.go` keeps
`c.URL` from the **first request of the connection** - our `OPTIONS` - and reads
`query := conn.URL.Query()` from it, and `reqTrackID` consults the same query.
So `backchannel=1` cannot be added at `DESCRIBE`: it has to be on the URL the
session opens with, before `OPTIONS`. And because `reqTrackID` reads a query
when there is one, the `SETUP` control URI must carry none, or the track is
looked up under the wrong id and the answer names another track's channels.
`RtspClient` therefore puts the flag on the `OPTIONS` URL and only there, and
`resolve_control` strips the query from the base before joining a relative
control. That this still holds is not something RTSP promises, so it is checked
against a live restream rather than assumed: `the_go2rtc_restream_still_offers_the_back_channel`
is an `#[ignore]`d test that connects to a go2rtc host named by
`XGVIEW_TALK_TEST_URL` and asserts the answer carries a `sendonly` audio media.
It is the test to run after a go2rtc upgrade, and its failure says the probe
assumption broke, not that the picture did.

**The header is session state, not a one-off.** `Require` is sent on the
`DESCRIBE`; a camera that took it is sent it again on the talk-back `SETUP` and
on the `PLAY`, because Profile T asks for it on the presentation as well and a
device expecting it there would otherwise open no back channel. A camera that
refused it is asked once more plainly, and the session then carries no header
at all - repeating what was already rejected would take the `PLAY` down and the
picture with it. `RtspClient::backchannel_require` holds which of the two this
session is. The `OPTIONS` that carries the query is tolerated the same way: a
`404` there is retried on the clean URL, and only a network failure is left to
the reconnect, so no part of the probe can end a session.

**The query is not free on a camera.** The first version left it on every
request and a Foscam direct (`192.168.27.40:88/videoMain`) answered `DESCRIBE`
with `404 Stream Not Found` - the parameter made the path a stream it does not
serve - so magnifying that camera lost the picture entirely. The flag is now
taken off again before the `DESCRIBE`, and the back channel is asked for the way
a camera reads it, with the `Require` header.

**Who puts the flag on the URL is part of the bug.** It came back a second time,
in the magnified view only, and the cause was that the channel manager appended
`backchannel=1` to the endpoint's own URL before opening the session: the client
then took the parameter for the caller's and stripped nothing, so it rode on
`DESCRIBE`, `SETUP` and `PLAY` and every direct camera but the one that tolerates
it answered `404`. The lesson is where the knowledge belongs - **only the RTSP
client knows which request reads the query and that it must be gone afterwards**,
so it both adds and removes it, and a URL that arrives carrying it is cleaned the
same way (`a_url_that_already_carries_the_flag_is_cleaned_before_the_describe`).
`Endpoint::talk` now carries the intent alone. The probe cost an afternoon
because the stand-alone probe tool passed a clean URL and therefore never
reproduced it: a probe has to take the same shape of input the product does.

A camera that will not take the header either - it answers `551 Option not
supported`, or `400` / `404` - is asked once more plainly, without the header,
and the session goes on with no back channel: the probe is allowed to fail, the
picture is not. What the SDP says is the answer, whichever request produced it.

**Sending is a clock, not a burst.** A 20 ms frame at 8 kHz mono is 160 samples:
the worker takes one from the queue every 20 ms, encodes it as G.711 (PCMU or
PCMA, whichever the track's `rtpmap` names) and writes it on the negotiated
channel, advancing the sequence number and the timestamp by 160 a packet. A queue
more than four frames behind is emptied instead of sent as a burst - the camera's
speaker wants the last 300 ms, not a backlog. Interleaved only: the back channel
is set up on the `TCP` transport, where the video's connection already carries
control.

**The track is fed continuously, silence included.** One packet a second was tried
while nobody talks, to save the 70 kbit/s of silence (1.5.33), and it was reverted:
with the audio going quiet after a call, some cameras stopped sending video too and
the session died of `no media data` thirty seconds later. `talk_gap` is therefore
the 20 ms frame rate on both arms today, and `TalkStream::silence_after` keeps the
timestamp on the wall clock rather than on the packet count, so the silence is the
camera's own speech path running - not a stream limping at a fiftieth of real time.
The cost is the 70 kbit/s while a camera with a back channel is magnified; the
alternative cost a black screen.

**What reaches the queue.** `cpal`'s input side runs at whatever rate and channel
count the device prefers; its callback mixes to mono and box-averages each
125 µs window - six input samples at 48 kHz, which is the anti-alias filter as
well as the downsample - and hands 16 bit samples on. Nothing is captured while
the switch is off, but the device stays open, so the start-up delay is paid once
rather than on every press.

**Android: the permission comes before the stream.** `cpal` reaches the
microphone through Oboe there, and Oboe refuses to open an input stream without
`RECORD_AUDIO` - a refusal that looks exactly like a box with no microphone. So
the manifest declares the permission (and `android.hardware.microphone` as not
required, because a television or a Shield has none), and the first press of the
talk switch asks the activity for it: `MainActivity.requestRecordAudio` answers
granted, or puts the system dialog up and answers `false`. The viewer says
"allow microphone access, then press it again" and the next press opens the
capture - the same shape as the storage permission an export asks for on Android
9. After that the two failures are distinct again: no permission (the dialog
path) and no device (`no microphone to talk into`).

**A call is full duplex, and the Audio tab can make it half duplex.** On the OPPO
the phone's own speaker came back through the microphone at a peak of 3003 while
the room sat at 150-300: a speaker beside a live microphone is a loop, and it
howls at some gain. Android's platform canceller is what takes it out there - the
capture and the playback both on the communication path, below - and a desktop's
speaker and microphone are far enough apart that the loop is not audible at a
normal volume, which is what `AppConfig::talk_mute` being off by default says.
The switch is for the machine where the two are close: ticked,
`call_mutes_speaker` silences the sound while the microphone is open - half
duplex, walkie-talkie style - and the far end is heard between calls rather than
during one. `sink.set_active(sound && !call_mutes_speaker())` in `apply_audio` and
`set_talking` is the whole of it; the sound switch itself is left as the viewer
set it, and the tab's hint says what the choice costs.

**Android: the capture and the playback are both the activity's, both on the
communication path.** `cpal` is no help for either half: an
`AcousticEchoCanceler` attaches to an `AudioRecord` session, and a media stream's
sound is not part of the canceller's reference signal - it only cancels what the
device plays as a voice call. So `MainActivity` opens both.

`startTalkCapture` opens an `AudioRecord` on `VOICE_COMMUNICATION`, attaches
`AcousticEchoCanceler` when `isAvailable()` says it can, and reads 16 bit mono
blocks on a thread of its own. The blocks come back through `nativeTalkPcm` into
`monitor_gui::mic::android_push`, which downsamples them with the same
`Downsampler` the `cpal` capture uses, rebuilt when a block reports a different
rate - so a phone recording at 44.1, 48 or 16 kHz reaches the camera as 8 kHz
either way. `startTalkPlayback` opens an `AudioTrack` with
`USAGE_VOICE_COMMUNICATION` and `CONTENT_TYPE_SPEECH` at the source's own rate (a
camera's audio is 8 or 16 kHz mono, and `AudioTrack` takes either, so nothing is
resampled here either), written non-blocking from the channel worker so a full
track drops a block rather than stalling the worker, which is also pumping the
picture. `monitor_gui::audio::Sink` is that track on Android and `cpal`'s stream
everywhere else, and the app only knows the name.

**The mode, the speakerphone, and the permission that makes them stick.** The
canceller is engaged by `MODE_IN_COMMUNICATION`, and in that mode a
voice-communication track is routed to the *earpiece* unless the speakerphone is
forced on - which is where the sound went for two rounds of this work, and why it
was barely audible at full volume. Both calls need
`android.permission.MODIFY_AUDIO_SETTINGS`, which the manifest did not declare:
`setMode` was refused with a line in logcat and nothing else, the mode stayed
`NORMAL`, and the track played into the earpiece. With the permission declared,
`enterTalkAudio` sets the mode and forces the speakerphone on, `leaveTalkAudio`
puts both back with the call volume it found, and the pairing is re-asserted when
the playback is opened as well, because the mode can be dropped between the
capture and the track. `startTalkCapture` answers -1 (the permission dialog is
up), -2 (no device) or 0/1 (opened, without/with the canceller), and the bar's
microphone is drawn from that answer - no guessing, no optimistic icon.

**The voice path is a call's, so the volume is too.** A voice-communication track
follows `STREAM_VOICE_CALL`, not the media volume the viewer turns up, and
`enterTalkAudio` puts that stream at its maximum for the call and
`leaveTalkAudio` restores it - which is what makes "the volume is already at
maximum" true on the path that matters. No makeup gain: with the routing fixed the
speaker is loud enough at 1.0, and a gain that clips a loud camera buys nothing.

**The hub's target is what turns the microphone on, and it has to be set.** The
capture pushes into `TalkHub` unconditionally while the viewer is talking, but
the worker only sends those samples when `talk.talking_on(index)` answers - and
that answers `target == Some(index) && talking`. The target is set by the
`ChannelCommand::Talk` handler in the pipeline, which is also what reopens the
sessions either side of a move; a version of that handler that only moved the
session's `talk` flag left the hub's target at `None`, so every packet went out
as silence and the camera never heard the viewer - one-way talk, from the day
the feature landed until it was noticed. The two must move together:
`talk.set_target(target)` sits beside `talk_target = target`.

**The back channel is fed continuously, not kept warm.** An idle talk channel was
tried at one packet a second to save the 70 kbit/s of silence (1.5.33), and the
cameras did not take it: after a call ended, the audio stopping was enough for the
camera to stop sending video, and thirty seconds later the session was reconnecting
with `no media data`. The 20 ms cadence is therefore kept while the back channel
is open, silence included; only the queue and the loop's budget are the picture's
business. See [`crate::pipeline`]'s `talk_gap`.

**The desktop still has no canceller.** WebRTC's AEC3 with the playback as its
reference signal is the step there - a C++ dependency and an audio graph that
keeps the two in step - and until it lands the half-duplex rule above is what the
desktop does.

**A camera can stall the picture with the talk-back's own transport, so the
transport never waits.** The talk-back shares the video's TCP connection, and a
write that blocks there blocks the loop that reads the picture: the camera stops
being read, the picture stops arriving, and the session reconnects. `RtspClient`
therefore queues interleaved frames and writes what the socket will take
(`flush_outbox`, polled non-blocking), dropping the oldest of a hundred frames
when the camera will not drain them, and RTCP goes out the same way. Audio is
worth less than the picture, and the picture is what the queue protects.
**Measured on the OPPO PBAM00** (Android 8.1, API 27, 2026-10-24). The wall was
started, the doorbell magnified, and the bar's microphone tapped: the permission
dialog came up, the grant was accepted, and the next press logged
`microphone opened rate=44100 channels=2` - Oboe took the device at its own rate
and the box-averaging brought it to 8 kHz. `AudioFlinger` shows the app's own
`RECORD` track on an input thread while it runs, and a temporary probe of the
pushed samples read peaks of 150-300 in a quiet room (so real audio, not a dead
silent stream). The session around it logged `talk-back track set up channel=4
codec=PCMU`. The SHIELD, which has no microphone, says so instead.

**A call takes the bar over.** While the microphone is open the strip carries one
control - a red square with the handset on it, the shape a phone draws on the key
that ends a call (two arcs: the receiver's back and its underside, not one line,
which read as a bracket at the size of a button) - and nothing else can be
pressed until it is pressed. The bar's idle clock is suspended for as long as the
call is up, because the one control that ends it would otherwise leave with the
strip eight seconds in; hanging up puts the fit, the sound switch and the
microphone back and the clock resumes from that press. Enter on the remote is
that press, and the selection is put back to the first control when the call
starts, since the fit it stood on before has gone.

**Idle cost, and the way it would go to nothing.** The back channel is acquired
with the session, not with the press: magnifying a camera whose media carries an
`audioback` track renegotiates that channel's session and SETUPs the track at
once, and from then on the camera's speaker is held open and the idle keepalive
above flows, whether or not anyone presses the microphone. Pressing it only
decides what goes into the packets. That is deliberate for now: the microphone
control is drawn from the answer the session really gave - no guessing, no
optimistic icon - and the press costs no negotiation at all, which is what makes
a press-to-talk button feel like a button. The price is the held channel plus the
continuous 70 kbit/s of silence while the picture is magnified - the idle rate
above is the spoken one, because the cameras wanted it that way.

The step that would remove the price is to acquire and release the *track* inside
the live session instead of reopening the session around it. The client already
has the pieces - `describe_backchannel` (the DESCRIBE that carries the ONVIF
header) and `setup_talk_interleaved` - and a TEARDOWN of the track's URL alone
leaves the picture's media untouched, so the video never blinks. The shape would
be: probe with the header when the camera is magnified and keep the SDP without
SETUPping the talk track (that answer is what can draw the microphone honestly),
SETUP the track on the press - one round trip, tens of milliseconds, no
renegotiation of the picture - and TEARDOWN it on hang-up or when the bar goes.
Cameras that refuse a mid-session SETUP would fall back to the present behaviour,
acquiring with the session. What keeps this out of the build for now is that it
moves a command into the pump loop that owns the client, and that a mid-session
SETUP after PLAY has to be verified against real cameras - the ones that answer
`551 Option not supported` are already known to need a fallback, and those are
exactly the ones a second SETUP would meet first.

**A bar that has gone is a call that has ended.** The strip is the call's whole
surface, so it is the call's existence: a press on the picture, `Back`, a pinch
or a wheel over the magnified picture, or a step to another camera all take the
bar down, and taking it down ends the call. That is one rule at the end of the
frame - `talking && !tile_bar.is_open()` - rather than each of those paths
remembering to hang up, which is what the earlier shape asked of them, and it is
why the idle has to be suspended rather than left to fire.

**The bar follows the viewport, whichever way the viewport moved.** Leaving the
magnification tears down the back channel and magnifying again reopens it, so the
switch disappears and returns with the session - and for a moment after
re-magnifying it can be missing until the new session reports its stats. That is
the same "appears when the stream says it can" rule as the sound switch; it is
not a failure. The one path that did not do this was **stepping the magnified
view** to the next or previous channel with an arrow or a swipe: `step_zoom`
moved the viewport and nothing else, so the sound stayed on the camera that was
left and the arriving camera's session was never asked for a back channel - its
bar carried no microphone at all, while entering the same camera from the grid
did. The talk target and the sink index are now moved by `apply_audio` on that
step as well, and it is the one place a new camera can enter the viewport
without going through `zoom_in`.

---

## 35. A call is a session of its own: the picture carries the picture, and RTP is not a heartbeat

*Landed 2026-10-25, in 1.5.47. Supersedes the last two paragraphs of §34: the
back channel is no longer taken when the picture is magnified, and the rule that
ends a call is no longer "the bar has gone".*

**What was wrong with the old shape.** The magnified session asked for the back
channel, set the `sendonly` track up and wrote a silence packet every 20 ms for
as long as the tile stayed magnified. Two costs, and the second is the one that
mattered: 70 kbit/s of nothing on a wall that may be magnified for hours, and a
camera's speaker held by a viewer who is not talking - a resource a camera may
only have one of. It also made the picture and the call the same session, so
anything that broke the call was a picture problem and anything that reopened
the picture was a call problem: magnifying reopened the session to add the
track, and stepping to the next camera reopened two.

**Three things replaced it, and each is independently testable.** The picture's
session asks for nothing (§34's header rules now apply only to the fallback
path). Whether a camera can be talked to is a question asked on a short
connection of its own: `OPTIONS` with `?backchannel=1`, `DESCRIBE` with the
Profile T header, the SDP read, the connection closed. A call is a third
connection, opened when the microphone is pressed and closed when it is released.

**The probe is `OPTIONS` and `DESCRIBE` and nothing else.** No `SETUP` means no
session identifier, which means there is nothing on the server to leave behind
and no `TEARDOWN` to send: the connection closing is the whole of the cleanup.
That is what makes it safe to ask a camera that is only being magnified, before
anyone has pressed anything - and it is why the answer is cached rather than
asked again on every frame.

**The answer belongs to an address, not to a camera or a channel.** A camera's
main and sub streams are two streams, and a back channel may be offered on one
of them; behind go2rtc the address is a stream name. So the cache is keyed by
the URL a call would be placed to, the interface resolves the magnified camera's
main stream to look it up, and a camera sitting in two slots is asked once. A
"no" expires after ten minutes, because a firmware or an account can change it;
a "yes" is kept for the run, because it is the answer the microphone is drawn on.

**Asking is not free of order.** The probe is sent after the schedule, never
before: magnifying reopens that channel on the main stream, and both commands go
down the same channel in the order they are sent. Sent first - from the same
place the talk target is set - the probe asks about the *sub* stream, the cache
key does not match the one the interface looks up, and the microphone never
appears. It is one line of ordering and it cost an afternoon.

**A call keeps itself alive, and this was the surprise.** The worker sends one
G.711 packet every 20 ms, and the first version of the stand-alone tool sent
exactly that and nothing else - the call died at thirty-two seconds with the
camera closing the connection under it. RTP is not a heartbeat: a camera times a
session out on its own clock and expects a *request*. `RtspClient::keep_alive`
sends a fire-and-forget `OPTIONS` at half the timeout the camera announced -
fifteen seconds on the D340W, thirty behind go2rtc - and a call then lasts as
long as the viewer wants it. The same worker reads the socket, because the
answers to those `OPTIONS` would otherwise pile up in the receive buffer and a
camera that has closed the session is only visible as a read that fails.

**Hanging up does not wait for an answer.** `TEARDOWN` is written and the
connection dropped: go2rtc does not answer it, and `RtspClient::teardown` waits
for the reply up to the client's own timeout, so a hang-up button took ten
seconds to do nothing. A session belongs to its connection as much as to its
identifier, so dropping the socket ends it either way - 283 µs, measured.

**Two sessions that must not interfere should not share one.** With the call on
its own connection, the picture's session can be thrown away and opened again
while the call keeps running, and a camera that closes one leaves the other
alone. That is now a mode of the stand-alone tool
(`talk_only --restart-picture N`) rather than a UI gesture, because the gesture
that used to force a reopen - opening a panel - is one the interface has since
made harmless. Both paths were measured on the fleet: forty-five seconds, the
picture's session dropped and reopened at ten, the call sent 2250 frames without
a gap.

**A camera that will not take a call gets the old arrangement.** `SETUP` of the
`sendonly` track alone, or the `PLAY` that follows, is refused by some devices -
they want the video set up first. That is a refusal of *this shape* of session,
not of the camera, and the picture's own session can still carry the media: the
worker hands the decision back to the supervisor, which reopens that channel with
`Endpoint::talk` set, and the old path feeds the audio as it always did. A
transport failure is the other case and gets no fallback - reopening would only
repeat it. The refusal is remembered for the run, so the next press goes straight
to the fallback instead of making the viewer wait for it again.

**The bar is the call, and a call makes the bar modal.** §34's rule - a bar that
has gone has ended the call, stated once at the end of the frame - was right
about the invisible call and wrong about everything else: a press on the picture,
a key that opens a panel, or reaching for the settings gear all took the bar
down, and with it the call. It is now the other way round: while the microphone
is open the bar stays where it is, a press that would put it away leaves it, a
panel opening over the wall no longer takes it down (the panel takes the focus,
not the strip), and a call ends on the handset, on `Esc` / `BACK`, or by leaving
the camera - which `set_target` already reaches from every direction.

**What the next protocol will need.** The channel is a trait with three methods
- how often, how many samples, and send - so a camera reached some other way
(Foscam's own TCP protocol is the one waiting, `talk/foscam.rs`) implements those
and nothing above it changes. The lifecycle deliberately stayed out of the trait:
`keep_alive` and `close` are asynchronous, an `async fn` in a public trait is not
object safe, and nothing here needs a second implementation to share them yet.

---

## 36. The speaker is chosen, and a stream that never asks for data is not kept

*Landed 2026-10-25, in 1.5.47.*

**A machine with two outputs has no "the" output.** A Debian kiosk here has a USB
audio dongle on card 0 and a television on HDMI at card 1 device 3. ALSA's
`default` is card 0, so the viewer played into a dongle with nothing plugged into
it while the picture was on the television - and there was no way to say
otherwise, because the sink asked `default_output_device()` and nothing else.
The settings panel now lists the platform's own devices next to a "system
default", stores the chosen name in the configuration, and reopens the sink when
it changes. The microphone gets the same list, for the same reason. Android is
left out: its capture runs on the voice-communication path the platform's echo
canceller needs, and there is no device there to name.

**The names are the platform's, and they go stale.** `plughw:CARD=PCH,DEV=3` on
Linux, `Speakers (Realtek(R) Audio)` on Windows, a device's own name on macOS.
None of them is stable against a driver update, a language change or a device
unplugged between two runs, so a name that no longer opens falls back to the
default and says so in the log. Storing an index instead would be worse: indices
move when a device is added.

**The list cannot be read while it is in use.** The first version asked the
platform for its devices on every frame, and on the kiosk the panel came back as
"the USB card and four HDMI ports" on start and then as two entries that it
stepped between and nothing else. An open device is exclusive: once the sink
holds `plughw:CARD=PCH,DEV=3`, the platform's enumeration no longer lists it, so
every frame was a list of everything *except* the device in use. The choice was
appended at the end to stay reachable, which made the next step from it wrap to
"system default" and then to the first real entry - a cycle of two. The list is
now read once, at start, before the sink opens anything, and kept; a device
plugged in later appears at the next start, which is when the sound is reopened
anyway. The lesson is not about audio: **an enumeration taken from a system that
is currently using one of the things it enumerates is not the enumeration you
want**, and reading it repeatedly turns a stable list into a moving one.

**A stream can be playing and write nothing at all.** This one cost an afternoon
and is worth writing down. On this kiosk the sound was silent with no error
anywhere: the PCM reported `state: RUNNING`, and `avail` grew by exactly 3 s of
frames per 3 s of wall clock - the hardware consuming, the application writing
nothing. The cause is in how ALSA reports readiness for a `dmix` PCM: `poll`
returns `POLLIN`, where a device backed by `hw:` or `plughw:` returns `POLLOUT`,
and `cpal`'s worker matches `Flags::OUT` exactly - anything else falls through to
`PollDescriptorsFlow::Continue`, which polls again and writes nothing. `default`
on a machine without PulseAudio or PipeWire is `dmix`, and that is exactly what a
minimal kiosk is. The measurements, from a `ctypes` probe that opens each device
the way `cpal` does:

| device | poll events | revents |
| --- | --- | --- |
| `default` (dmix) | 41 | 1 = `POLLIN` |
| `sysdefault` | 41 | 1 = `POLLIN` |
| `plughw:CARD=Audio,DEV=0` | 44 | 4 = `POLLOUT` |
| `hw:CARD=PCH,DEV=3` | 44 | 4 = `POLLOUT` |

So the sink counts callbacks and expects one *after* the stream has settled: a
device that keeps asking for data - every period, twenty-odd milliseconds - is
kept, and one that has stopped asking is dropped with a warning. That is a guard,
not a fix, and it does not catch this case on its own: the dmix stream here does
call back (the guard passes) and still writes nothing, so the write path is where
that one is lost. **The real answer is to choose the device** - `hw:CARD=PCH,DEV=3`
measured `avail` going *down*, which is a stream being fed - which is why the two
changes landed together.

---

## 37. A frame that runs long says so, and says what was on it

*Landed 2026-10-25, in 1.5.47.*

**The question "why does it stutter" is answered by a number, not by a look at
the code.** Two rounds of this were spent guessing: the settings panel felt slow,
the guess was the device enumeration, the enumeration was fixed, it still felt
slow, and the second guess - the label read on every frame - was right. Both were
found by reading, not by measuring, and the second one only after the first had
been ruled out by hand.

So the frame is timed. `XGVIEW_FRAME_MS` names a threshold in milliseconds:

```sh
XGVIEW_FRAME_MS=16 RUST_LOG=xgview::frame=info xgview
```

```text
INFO xgview::frame: a frame ran long ms=8.286897999999999 swallowed=48
     scene="wall settings=Streams channels=10 textures=10 decoder=ffmpeg"
```

`swallowed` is the frames that ran long inside the same second and were not
written - one line a second, with the count carried into the next, so a wall that
stutters on every frame cannot drown the log it is meant to explain. `scene` says
what was being drawn: `wall` or `magnified`, then any of `settings=<tab>`,
`layouts`, `blank`, `call`, and the counts that matter - channels, pictures on
the GPU, which decoder.

**What it measures is the frame, not the wait for the display.** The two clocks
are read at the top and the bottom of `update`, so the number is the work the
viewer does between two repaints. That is the part the viewer can do something
about; a frame that is short here and still arrives late belongs to the
compositor or the GPU, and no amount of work in this codebase will move it.

**Off by default, and cheap when off.** No threshold means `None` in the app and
one `Option` check a frame - the clocks are not read at all. The description is
built only for a frame that is going to be written, so the usual frame allocates
nothing for this.

**What it said, on the kiosk, ten pictures on the wall, threshold at 1 ms:**

| what was drawn | frames sampled | mean | max | repaints/s |
| --- | --- | --- | --- | --- |
| the wall | 11 | 2.85 ms | 5.46 ms | 42 |
| wall + settings, Display | 2 | 3.44 ms | 4.60 ms | 48 |
| wall + settings, Cameras | 14 | 3.66 ms | 7.32 ms | 46 |
| wall + settings, Streams | 51 | 3.81 ms | 8.29 ms | 47 |

The page that had been reading two files under `/proc` per row per frame now
costs about a millisecond a frame over the bare wall, against a budget of 16.6.
At a 16 ms threshold nothing at all was reported, on the wall or on that page.

The samples are one a second by design, so the table is a sample of frames rather
than a distribution - enough to tell "under the budget" from "over it", not enough
to say what the ninety-ninth percentile is. A run that wants the distribution
sets the threshold to 1 ms, which on this hardware reports very nearly every
frame, and keeps the log.

---

## 38. A maker's own protocol, and the one number that was wrong in the notes

*Landed 2026-10-25, in 1.5.52.*

**Why a second way in at all.** Nine Foscam cameras here, and the standard back
channel serves none of them: eight answer a `DESCRIBE` with no `sendonly` media,
and the ninth - the MGS5030, `.42` - offers it, negotiates the track, and then
plays silence. A camera agreeing to a back channel is not a camera with a
speaker behind it, which is why the maker's own protocol is preferred wherever
one is known: it is the only route measured to be *heard*.

**Which way in is decided from what the camera calls itself**, not from what it
answers: an `OPTIONS` comes back with no `Server` header at all, but the `401`
that answers a `DESCRIBE` carries the maker in its realm - `Foscam IPCam Living
Video` on eight of them, `Foscam` on the one with other firmware - and that
arrives before any credentials are sent, so identifying costs nothing extra. The
choice is a small pure function (`talk::route_from`), which is what makes it
testable without a camera.

**The protocol is TCP on the camera's own port**, the same 88 its RTSP lives on:
a `SERVERPUSH` request, a login block with the credentials in clear, and then
976-byte frames of 8 kHz 16-bit PCM every 60 ms. Nothing is encoded and nothing
is resampled - the talk hub already produces exactly the payload - so the channel
is a packetiser and a socket.

**The one number that was wrong.** The private notes said the login block carried
thirty-two bytes per credential. It carries **sixty-four**, and with thirty-two
the password lands sixteen bytes early, the camera answers `01` where a good
login answers `00`, and then drops every frame in silence. Two rounds of "the
tone is not audible" went into that; the fix is four bytes of arithmetic in a
struct.

**What finally settled it was a capture of the camera's own client**, and how to
get one is worth writing down because the obvious routes all fail: PCAPdroid's
adb control intents are ignored on 2.0.2, `run-as` needs a debuggable app, and
`/sdcard/Android/data/<package>` is unreadable to the shell. What works is
switching its dump mode to **HTTP server** in the app, starting the capture by
hand, and `curl -L http://<phone>:8080/` from the machine - it answers `302` to
`/PCAPdroid_<date>.pcap` and streams. The capture is `LINKTYPE_RAW`, which is
thirty lines of Python to walk.

**And the protocol has exactly one piece of feedback**, which is worth knowing
before reaching for a speaker: the fourth word of the login reply. `00 00 00 00`
is accepted, `01 00 00 00` is refused. Everything after that is silent whatever
happens - a wrong password looks exactly like a right one, and a frame is never
acknowledged. Which is why the settings gain a test tone: it is the only way a
person can tell whether the far end of this is a speaker or an empty jack.

## 39. A number is not an event: the statistics leave the channel

*Landed 2026-10-28, in 1.5.67.*

**What was wrong.** `StreamEvent::Stats` travelled on the same unbounded
crossbeam channel as the state changes, and the interface drained it in
`poll_events`, which runs on a repaint. A repaint is not a certainty: on Android
the app in the background stops being drawn, and on the desktop a covered window
does too. The channel went on filling meanwhile - one sample per channel every
`STATS_INTERVAL`, so eight a second on a 4x4 wall, each carrying a `camera_id`
`String` - and nothing bounded it. An hour away is 28,800 samples; a night is
more; a process that is never closed never stops.

**Why a bounded channel was not the answer**, though it is the obvious one. The
same channel carries `State`, and a bounded channel cannot drop *only* the
statistics. `try_send` would drop a state change when it mattered most - a
channel that failed while the app was away would come back saying it was still
running until the next transition - and `send` would park a runtime thread on a
full queue, which with an interface that is not draining is not a pause but a
stopped session.

**The rule the two kinds of message divide on**: a change has to be seen, a
measurement does not. `State`, `Transition`, `Talk` and `CallFailed` mark
something that happened once; a sample of the statistics describes the stream as
it is at the instant it is taken, and the next one replaces it whole. An
intermediate sample that nobody read is worth nothing, and the newest is the
entire truth. So the numbers left the channel and became a store -
`StatsStore`, next to `FrameStore`, doing what `FrameStore` already did for
pictures and for the same reason. A publish replaces the previous sample, so an
interface that stays away costs each channel one sample however long it stays
away, and a repaint that comes back reads the current numbers rather than a
backlog of old ones.

**Three details that are the whole of the correctness.**

The sample count is **global to the store, not per channel**. The interface
applies a sample when the count has moved, and the count has to keep rising
across a `clear` - a per channel counter that restarted at one would make a new
session's first sample look like one already applied, and the channel would show
nothing at all.

**A sample is dropped whenever the session that took it stops existing**: at the
end of an attempt, when a channel gives up, when it is suspended, and when its
task is aborted to be replaced - a switch, the decoding preference, a call
falling back to the picture's session. What it measured belonged to that
session, and the next one has its own codec, resolution and rate. Two of those
are worth their own line.

The **switch** is the one that shows a picture. `switching_from` is what keeps
the last frame of the stream being left on screen until the new one delivers
(`30.`), and a sample of the old stream applied after the transition ends that:
the numbers say `total_frames > 0`, which is the signal that the new stream has
data, and the held frame is let go for a black tile. Since the store has no
ordering against the channel, a sample published in the half second before the
switch is read after it - a quarter of all switches, not a race.

The **give-up** case is its own line because nothing will publish over that
sample again: a channel that failed would otherwise go on showing the rate it
had, for as long as it stayed failed.

**The interface reads the store after draining the events**, not before. The two
have no ordering between them - a sample published before a `State` may be read
after it - so reading last is what keeps a sample from a session that has just
ended from being applied over the state its ending set. That is also why the
`State` handler zeroing `fps` on `Connecting` still means something.

## 40. A rename is atomic, not durable: what a power cut does to the configuration

*Landed 2026-10-28, in 1.5.68.*

**What was there.** `AppConfig::save` wrote the JSON to `config.json.tmp` and
renamed it over `config.json`. The rename makes the *change* all-or-nothing,
which is the part everyone remembers, and it says nothing about whether either
file is on the disk - and neither the write nor the rename was followed by a
sync. A wall is a box that gets switched off at the mains rather than shut down,
so that gap is the normal way this program ends, not an exotic one.

**What a cut in that gap actually produces depends on the filesystem**, which is
why this went unnoticed for so long. ext4 has a heuristic for exactly this
pattern - `auto_da_alloc`, since 2.6.30 - which notices a write to a new file
followed by a rename over an existing one and forces the data blocks out before
the rename commits. Editors and configuration savers do this everywhere, so the
heuristic exists, and on a stock ext4 the outcome is the old file or the new one.
XFS, btrfs and the f2fs that Android uses under `/data` have no such rule: the
rename is a metadata operation and is committed on its own schedule, so a cut
after the commit and before the data is written leaves the name in place with
nothing behind it.

**An empty file is the outcome worth being afraid of**, not a stale one. `load`
reads the text, `from_json` fails on nothing at all, `load_or_default` logs and
starts on the defaults - the wall comes up with no cameras on it. The file is
deliberately left alone at that point ("it is the user's"), but the first
settings change saves the defaults over it, and by then there is nothing left to
recover. A stale file would have been recoverable; an empty one is not.

**The fix is two syncs, and they cover different losses.** `sync_all` on the
temporary file before the rename puts the bytes on the disk first, so the name
can never arrive ahead of its contents. The fsync of the *directory* afterwards
is what makes the rename itself durable: the name lives in the directory's own
data, and a cut before that reaches the disk takes the whole save back to the
file it replaced - the previous configuration, which is the good failure.

**Two platform notes.** A filesystem with no directory to flush - a FAT stick,
which `XGVIEW_CONFIG_DIR` lets a portable deployment point at - answers `EINVAL`
to that fsync; the file itself is already synced, so the error is treated as "as
durable as this filesystem gets" rather than as a failed save. On Windows a
directory cannot be opened as a file at all, so the renamed file is flushed
instead: NTFS keeps a file's name in its own record, and flushing it is the
durability the platform offers. It has to be reopened for writing to do that -
`File::open` gives a read-only handle and `FlushFileBuffers` refuses it with
`os error 5` - which is what the first version of this did, and what a `cargo
test` on the host caught that a `cargo check` inside WSL could not: the unix
branch is the only one that compiles there. **Run the platform's tests, not just
its type check**, when a `cfg` branch is the thing being added.

The cost is one fsync per save, and saves are debounced - `SAVE_DEBOUNCE` after
the last change - so it is not on the path of anything a person waits for.

## 41. The save keeps the version it replaced, and the load prefers it to the defaults

*Landed 2026-10-28, in 1.5.68.*

**Durability is a promise the platform can break.** The syncs in §40 are what
makes a save survive a cut on a filesystem that honours them; a filesystem that
ignores `fsync` - some SD cards and USB sticks, an Android phone whose vendor
tuned the flush away, a network mount - answers the call and does nothing. A
wall is also moved, cloned from an image, and copied off a drive that was pulled
out mid-copy. All of those end with a configuration that cannot be read, and the
previous behaviour was to answer that with the defaults, which is the one answer
that loses the cameras.

**So `save` keeps what it is about to replace**, as `xgvconfig.json.prev`, and
`load_or_default` answers an unreadable file with that copy instead of with the
defaults. The wall then comes back one settings change out of date, which is a
wall.

**The copy is written before the replacement, not after it.** Read the old file,
write the copy to `config.json.prev.tmp`, sync it, rename it onto `.prev`, and
only then write the new configuration. Keeping it afterwards would be simpler and
wrong: a cut between the two would leave a new configuration beside a copy of the
version before *that* one, and the copy would be the newer file. The order is
what makes `.prev` mean "one save ago" rather than "some other save".

**Two copy names, and they are not interchangeable.** The interface already kept
the configuration an import replaced, as `.json.bak`, before adopting a sealed
document. That is a different thing from a save's copy - it is written once per
import, by a different code path - and the load tries `.prev` first because a
save's copy is the newer of the two. This surfaced as a failing test: the harness
called `save` on the import copy, so the two paths kept overwriting each other's
file and the distinction the test was written to check could not exist. The
import copy now goes through `save_copy`, which is `write` without the
`keep_previous` step, and a copy of a copy is no longer litter beside the
configuration.

**The unreadable file is still not overwritten.** Recovery reads `.prev` and
returns it; the broken file stays on the disk, because it may be the user's own
edit and it is the only thing left that says what they meant. What the
configuration *is* at that moment is the recovered copy, so the next save writes
that over the broken file - which is the moment the old bytes stop being
recoverable, and the right moment for it.

**A copy that cannot be read is not a reason to fail the save.** `keep_previous`
logs and lets the save continue: a wall that cannot keep history is still better
than a wall that cannot save. The same for the fresh install, where there is
nothing to keep - `NotFound` is the expected answer, not an error.

## 42. One line ending for the whole tree

*Landed 2026-10-28, in 1.5.69.*

**What was there.** No `.gitattributes`, and `core.autocrlf=true` - which turns
out not to be this repository's setting at all, but the bundled PortableGit's
system config on the machine the tree was first cloned on. The index held LF for
everything, because `autocrlf` normalises on the way in, but twelve files were
CRLF in the blob *and* in the working copy, and the other 118 were LF in both.
The twelve were the audio-related sources (`monitor_codec/src/audio.rs`,
`ffmpeg_audio.rs`, `g711.rs`, `monitor_core/src/audio.rs`, `mse.rs`,
`reboot.rs`, the two `audio_live`/`audio_probe` examples, `monitor_gui/src/
audio.rs`), two `monitor_android` Java files and `bug_report.yml`.

**Why it matters more than it looks.** A clone made with `autocrlf=false` - a
Linux box, a colleague's git, a CI image - checks those twelve out as CRLF and
the rest as LF, and the split moves around with whoever touched the file last.
Editing a CRLF file in a tree where git expects LF is a whole-file diff that
says nothing about the change; the same file then looks different on two
machines for no reason anyone can find later. A `.gitattributes` travels with
the clone and overrides `core.autocrlf`, which is the only place this can be
decided once instead of per machine.

**`rustfmt.toml` with `newline_style = "Unix"` is not the fix**, and it is worth
being clear about why: it only covers `.rs`, only applies when rustfmt writes the
file, and `cargo fmt` is not run here - `cargo fmt --check` reports whole-file
differences across the tree, because the sources were never formatted with it.
The default, `Auto`, preserves whatever endings a file already has, so the option
only settles the endings for the day someone runs the formatter anyway or an
editor does format-on-save. It is in the tree for that, with a comment saying so,
and it is not what makes the tree LF. The `.gitattributes` is.

**The renormalise is two steps, not one.** `git add --renormalize .` rewrites the
blobs in the index; it does not touch the working copy, because an attribute
governs how git converts content, not what is already on disk. `git ls-files
--eol` keeps reporting `w/crlf` for the twelve until each file is checked out
again - `rm` them and `git checkout --` them, which writes through the new
`eol=lf` and produces LF. Skipping that leaves a tree whose index says LF and
whose files are still CRLF: clean to `git status`, wrong to every tool that reads
the bytes.

**How to prove the commit is only endings**: `git diff --cached
--ignore-cr-at-eol --numstat` reports `0 0` for every converted file. If a line
count shows up there, something else changed in the same commit.

**Nothing in the tree needed CRLF.** The six `.ps1` scripts were already LF and
run, and `assets/icons/windows/xgview.rc` was already LF and `rc.exe` compiles
it, so there was no file to carve an exception out for. The binary list in
`.gitattributes` is spelled out rather than left to `text=auto`'s NUL-byte sniff:
a keystore or an icon through a line-ending conversion is not a failure worth
leaving to a heuristic.

## 43. Two TLS implementations, and a tokio nobody used

*Landed 2026-10-28, in 1.5.70.*

**What was there.** `tokio = { features = ["full"] }` in three manifests. The
root package - the two binaries - names no tokio API at all: `src/main.rs` and
`src/bin/xgview-cli.rs` are `std::thread`, `std::process` and `std::time`.
Cargo unifies features across the graph, so that one line turned on `process`,
`signal`, `fs`, `io-std` and `parking_lot` for every target anyway, none of
which anything in the workspace calls.

**And rustls had two providers compiled in.** `monitor_core` asked for
`rustls = "0.23"` with the default features, which are `aws_lc_rs`; reqwest's
`rustls-tls` feature enables `__rustls-ring`, which pulls `ring`. Feature
unification does not pick one - it compiles both, and `cargo tree -i ring` and
`cargo tree -i aws-lc-rs` printed the same tree under each. The explicit
`aws_lc_rs` in `pipeline/ws_session.rs` was naming a provider that only half the
build was using.

**This was not a bug, and it is worth being exact about why not.** reqwest
builds its config with `ClientConfig::builder_with_provider` and falls back to
ring itself (`reqwest/src/async_impl/client.rs:765`), so nothing ever asked
rustls to guess. Had it called `ClientConfig::builder()`, rustls'
`get_default_or_install_from_crate_features` returns `None` when both features
are on and panics with "make sure exactly one of the 'aws-lc-rs' and 'ring'
features is enabled" - so the latent trap was there, and the explicit provider
in `pipeline/ws_session.rs` was likely what kept it from being found. The cost
paid was size and build time, not behaviour.

**Measured**, same source, same profile (thin LTO, `codegen-units = 1`,
`strip`), only the dependency lines differing between the two builds:

| | before | after | |
|---|---|---|---|
| `xgview.exe`, release | 22,005,760 | 20,594,176 | −1.35 MB (−6.4 %) |
| `libmonitor_android.so`, arm64 | 17,150,224 | 15,101,640 | −1.95 MB (−11.9 %) |

The APK is deflated, so the packaged saving is smaller than the library's; the
library is the number that is comparable across builds.

**The provider kept is ring, not aws-lc-rs**, for three reasons: reqwest already
wanted it, so the change is four lines in `pipeline/ws_session.rs` rather than
a `-no-provider` feature plus a process-wide `install_default()`; it is the
smaller of the two; and `aws-lc-sys` is built with cmake, so dropping it takes
cmake out of the build entirely - `cmake` and `fs_extra` left `Cargo.lock`
alongside `aws-lc-rs` and `aws-lc-sys`. What is given up is TLS 1.3's
post-quantum key exchange (`prefer-post-quantum` arrives with rustls' default
features and needs aws-lc-rs), which for a camera stream on a LAN is nothing.

**What tokio is asked for now**, and why each: `rt` (`spawn`, `JoinSet`,
`Handle`), `net`, `io-util`, `time`, `sync`, `macros` in `monitor_core`;
`rt-multi-thread` plus `net` and `time` in `monitor_gui`, because the runtime it
builds with `enable_all()` only has io and time drivers if those features are in
the build. The examples are `#[tokio::main]` programs and the tests use
`#[tokio::test]`, so `rt-multi-thread` and `macros` also appear in
`monitor_core`'s **dev**-dependencies - dev-dependencies do not reach the shipped
binary, and that is the only place a multi-thread runtime is needed on that side.

**How to keep it from coming back.** `cargo tree -i aws-lc-rs` must fail;
`cargo tree -e features -i tokio` lists the features that are actually on;
`cargo tree -d` for duplicates. The `ring` in `pipeline/ws_session.rs` is what
makes the choice visible at the point of use - with `default` features it is
possible to re-add a provider without touching a line of code.

**Left alone, deliberately.** `cargo tree -d` still reports duplicates, and they
are not all ours to fix: `calloop` 0.13/0.14, `smithay-client-toolkit` 0.19/0.20,
`rustix`, `linux-raw-sys`, `hashbrown`, `self_cell`, `miniz_oxide` and
`rustc-hash` come from winit and eframe disagreeing with themselves. `thiserror`
1/2 and `syn` 2/3 are pulled by crates we only consume. The three we could act
on are `getrandom` (0.2 ours, 0.3 from `ahash`, 0.4 from `uuid`), `base64`
(0.22 ours, 0.23 from `hyper-util`) and `webpki-roots` (0.26 from
`tokio-tungstenite`, 1.0 from reqwest); each is a few kilobytes, and the
`getrandom` bump changes the call in the sealed-configuration key path, which is
not worth re-testing for that.

## 44. The boot receiver is exported, and that is written down

*Landed 2026-10-28, in 1.5.71.*

**The finding.** `BootReceiver` is declared `android:exported="true"` with an
intent filter for `BOOT_COMPLETED`, `LOCKED_BOOT_COMPLETED` and the two
`QUICKBOOT_POWERON` variants. `BOOT_COMPLETED` is a protected broadcast, so no
third-party app can *send* it - but an intent filter only governs implicit
resolution. An explicit intent names the component and is delivered regardless,
so any app on the box can name `.BootReceiver` with any action and make the
viewer come to the foreground. `onReceive` reads the action to log it and does
not check it.

**The action check is not the fix, and it is worth saying why**, because it is
the obvious first idea. The action of the intent is chosen by the sender: an
app that wants this to happen sends `android.intent.action.BOOT_COMPLETED` and
an action allow-list is satisfied. Checking it would only reject senders who got
the action wrong, and nobody deliberately does that. The other half of the idea -
allow-listing the *sender* - has no API behind it: a manifest receiver is not
told the uid of whoever sent the broadcast, unlike a bound service where
`Binder.getCallingUid()` answers. There is nothing to compare against.

**The only real switch is `exported="false"`, and the documentation is
explicit** that it does not cost the system broadcasts: "If 'false', the only
messages the broadcast receiver receives are those sent by the system,
components of the same application, or applications with the same user ID." The
standard boot actions are sent by the system server and keep arriving.

**What stops it being false here is `QUICKBOOT_POWERON`.** The vendor variants
are sent by the ROM's own apps, and a vendor app that is not platform-signed
runs under its own uid, which a non-exported receiver refuses. The failure that
buys is a wall that does not come back after a power cut - the single thing this
receiver exists for, on exactly the boxes that need it most. That is not a trade
to make on the strength of a documentation page.

**What bounds the risk instead.** `onReceive` starts the package's launcher
intent and does nothing else: no configuration is read, nothing is written, no
privileged API is reached. The start is still subject to the Android 10+
background-activity-start restrictions, so on a box where XGView is neither the
launcher nor a `SYSTEM_ALERT_WINDOW` holder the attempt fails by itself. The
worst case is the wall appearing in front of whatever was on the screen.

**Where this is recorded**: the comment above the `<receiver>` in
`AndroidManifest.xml`, next to the attribute it is about, and a pointer to it in
`BootReceiver`'s javadoc that also says to keep the receiver's work bounded to
starting the launcher intent - that bound is what makes the trade acceptable. If
a box is ever confirmed to start through `BOOT_COMPLETED` alone, flipping the
attribute is the improvement, and the comment says so.

## 45. The boot receiver does not run before the user unlocks

*Landed 2026-10-28, in 1.5.71.*

**What was there.** `BootReceiver` was declared `android:directBootAware="true"`
and listed `LOCKED_BOOT_COMPLETED` beside `BOOT_COMPLETED` - the pair that looks
like "start as early as the platform allows", which is the right instinct for a
wall that has to come back after a power cut.

**It could not do that, for three reasons that all point the same way.** The
configuration lives in credential-encrypted storage - the entry point hands
`getFilesDir()` to `set_config_home` - so before the user unlocks there is no
camera list to draw. None of the three activities is direct boot aware, so the
`startActivity` below is refused by the system outright; the `catch` that logs
it is what ran. And had the start somehow succeeded, the viewer would have come
up on the defaults with no cameras, and would not re-read the configuration when
the user unlocked, because the process was already running.

**What it cost while it was there.** On a box with a lock screen, a failed start
and a `could not start the activity` line at every boot. On a box without one -
which is the normal TV box - the device is unlocked from the moment it boots, so
`LOCKED_BOOT_COMPLETED` and `BOOT_COMPLETED` arrive one after the other and the
receiver launched twice; the second was a no-op bring-to-front only because the
activity is `singleTask`.

**So both declarations are gone**, and the manifest now says why in the comment
above the receiver. What is left is the earliest moment the wall can actually be
drawn: `BOOT_COMPLETED`, after unlock. On a lockless box that is immediately
after boot, which is the case the receiver exists for; on a locked box it is
after somebody unlocks, which is later than the old code tried and the first
moment it could have worked.

**The other direction was considered and is worse.** Making direct boot real
means moving the configuration to device-protected storage, which is encrypted
with a device key rather than the user's credential - so the camera passwords in
it become readable to anything running before unlock, and the viewer would then
have to draw over the lock screen, which on a box that has a lock is precisely
what the operator does not want. A wall is not an alarm clock. If a deployment
needs the wall up before unlock, the answer is to take the lock off the box or
make XGView its launcher - not to weaken the storage the credentials sit in.

## 46. The earliest panic had nobody to restart it

*Landed 2026-10-28, in 1.5.71.*

**What was there.** `MainActivity.restartSoon` - the one path that brings the
wall back after a renderer panic - began with `final MainActivity self =
instance` and gave up when that was null, logging `no activity to restart with;
leaving the viewer down`. `instance` is assigned *after* `super.onCreate`, and
the native thread starts *inside* `super.onCreate`. A renderer that panics on
its first frame therefore panics in the one window where there is no activity
to ask, and the process exits with nothing scheduled to bring it back.

**On a wall that is the worst case, not an edge one.** Nobody is standing in
front of the box; a black screen stays black until somebody notices. Every other
failure on this path has a fallback - Vulkan to GL, GL to a bounded restart -
and this one had none.

**The fix is a context that exists earlier.** `onCreate` now takes
`getApplicationContext()` before `super.onCreate` and keeps it in `appContext`;
`restartSoon` uses the activity when there is one and that context when there is
not, and `mayRestart` takes the context rather than reaching for the activity.
Everything a restart needs - package manager, alarm service, shared preferences
- is reachable from it, and the restart limit still applies, so a driver that
panics on every launch still stops after three tries instead of looping.

**What this does not fix, and how to tell them apart.** A start that the system
refuses (Android 10+ background activity start with no exemption) and a wall
that comes up behind the launcher look the same from the outside - a process
that is running and a screen that is not showing it. Neither is a renderer
failure, so neither goes through `restartSoon`. The logcat line to look for is
`Background activity start ... blocked` from `ActivityTaskManager` for the
first, and `dumpsys activity activities` naming the launcher as the resumed
activity for the second.

## 47. Start on boot was a single shot in a race it could lose

*Landed 2026-10-28, in 1.5.71; the retry, and the two failures the retry
exposed, followed the same day.*

**The report was "sometimes the picture does not come up".** The receiver fires,
the process starts, and the wall is not on screen - sometimes. Two boots of the
same box, read out of the `events` buffer (`wm_on_resume_called`), say why:

```
        boot A                     boot B
13:19:52.143  tvlauncher   13:28:21.129  tvlauncher
13:19:52.942  Projectivy   13:28:21.829  Projectivy
13:19:53.433  Projectivy
13:19:53.868  xgview       13:28:21.908  xgview
```

Both boots started from `FallbackHome` (boot A at `13:19:48.692`, boot B at
`13:28:17.061`) and both had `BootReceiver` start the wall at the same point in
the sequence. The margins were 435ms in boot A and 79ms in boot B.

`Projectivy` is a third-party launcher (`com.spocky.projengmenu`) that starts
itself at boot with `CATEGORY_LEANBACK_LAUNCHER` from its own uid - twice in
boot A - and its accessibility service takes the foreground back when it sees
a `HOME` press. It is not the default home; `com.google.android.tvlauncher` is.
So the wall and that launcher are two independent boot launches with no order
between them, and the winner is whoever resumes last. The margins measured were
435ms and 79ms. A boot where the disk is busier or the native thread is slower
puts the wall second, and nothing looked again: `BootReceiver` starts the
activity once and `MainActivity` did not even override `onPause`, so being
covered was invisible to it.

**The fix is a bounded re-assert, not a fight.** `MainActivity` now keeps a
grace window open for `BOOT_GRACE_MS` (60s) when the launch carries the
`FROM_AUTOSTART` extra that `BootReceiver` already set - a manual open gets no
window, because covering it would be wrong. Inside the window, `onPause`
schedules `takeForegroundBack` 1.5s later; that re-sends the *launcher* intent -
`LauncherActivity`, the entry the boot receiver uses - and schedules the next
attempt itself, stopping at `BOOT_REASSERT_LIMIT` (2) attempts. Past the window,
or past the limit, a `HOME` press is the viewer's and is obeyed. Those two - the
window and the count - are the only bound; an earlier version also had one on
time on screen, and the paragraph after next is about why it went.

**`onUserLeaveHint` cannot tell a cover from a `HOME` press on this box.** It is
the documented way to know that the viewer left rather than being covered, so it
was implemented first: set a flag there, and have `onPause` obey instead of
answering. The device disproved it. A boot with nobody touching the remote:

```
14:11:32.948  xgview MainActivity started
14:11:35.581  Projectivy starts itself again (uid 10108, no input)
14:11:35.602  viewer left the wall        <- onUserLeaveHint fired
14:11:35.978  paused; leftByUser=true     <- so the wall let it stay in front
```

No key was pressed and no `keyevent` appears anywhere in the capture; the
launcher simply started itself and the callback fired anyway. Gating on it
therefore silenced the one case the whole mechanism exists for. It was removed
rather than fixed: there is no reading of that callback on this ROM that keeps
the case it was meant for.

**Time on screen was the next attempt, and it was worse than nothing.** The
replacement was `SETTLE_MS` (6s): `lastResumedAt` stamped in `onResume`, and a
pause within six seconds of it answered while anything later was left alone. The
reasoning was that the cover this exists for arrives about three seconds after
the wall appears - measured once, at `14:18:52.282` (`shown=2671`, answered by
`covered during boot (1/2)` at `14:18:53.824`, wall back afterwards). Three boots
after it landed:

```
wall resumed    +513ms over Projectivy   -> Projectivy back, seconds later
wall resumed    +789ms over Projectivy   -> Projectivy back, seconds later
```

In both the wall had been on screen for longer than six seconds by the time it
was covered, so `shown >= SETTLE_MS` and it obeyed - the wall stayed behind with
no attempt made. The number that was supposed to protect a `HOME` press also
suppressed the cover it was measured against, because "on screen for a while" and
"the viewer has seen it" are not the same thing when a launcher starts itself
late. Removed; the window and the count are the bound.

**The 1.5s delay is not padding.** Measured on the same box: `HOME` at
`13:26:53.625`, tvlauncher resumes at `53.854`, and Projectivy takes the
foreground at `54.989` - 1.1s *after* the press. Re-asserting as soon as the
wall was paused would have been overwritten by that. Waiting put the re-assert
at `55.203`, and the wall was back at `55.727`.

**Verified on the device**, all with `adb`, at the first pass's 3 in 120s:
covered once → back on top, log `(1/3)`; covered again → `(2/3)`; third time →
`(3/3)`; fourth → no log and the launcher stays. After the window expired,
`HOME` → the launcher stays and no re-assert runs. That run was read at the time
as the re-assert working; it was not. The same code was later shown to be a
no-op (see below), so what put the wall back in those three cases was the system
returning to the previous activity once the launcher's own start failed to take,
and the log line only coincided with it. What that run did establish is the
limit and the window: the fourth cover ran no attempt and the expired window ran
none either.

**The limits were then tightened to 2 in 60s.** On that box the three attempts
were spent inside 33 seconds (`13:26:55.203`, `13:27:10.791`, `13:27:27.875`),
which left the remaining 87 seconds of the window unguarded - the width bought
nothing and only lengthened the argument with a launcher that wanted the screen.
A minute covers the boot burst, which is over within seconds of the launcher
settling, and two attempts cover a launcher that takes the screen back once more
after we have answered.

**Re-sending the activity's own intent does nothing, and that was the bug.**
The first version re-sent `getIntent()`, reasoning that the activity is
`singleTask` so it would land as `onNewIntent`. Measured: two attempts, both
logged, both `START u0 {flg=0x34000000 cmp=com.xhbl.xgview/.MainActivity}`, and
neither produced a `wm_on_resume_called` - the activity was still there
(`visible=true`, still paused) and the launcher stayed in front. The activity is
already the root of its task, so the very flags that bring a task forward make
`ActivityStarter` read the start as "already at the top, deliver a new intent".
Starting the exported `LauncherActivity` instead does move the task forward, and
it also picks the right one of the two orientations. Verified: `(1/2)` at
`13:59:59.771`, `LauncherActivity` started at `59.779`, `MainActivity` at
`14:00:00.376`, wall back on top.

**An attempt that loses used to be the last one.** The trigger was `onPause`, and
a cover is one pause: an attempt that lost left the wall paused, so no further
`onPause` ever came and the second attempt was never scheduled - the limit read
"2" but meant "1". Measured at 3 in 120s: `(1/2)` at `13:49:24.186`, the
launcher's own start at `24.946`, and no `(2/2)` for the rest of the window.
`takeForegroundBack` now schedules the next attempt itself, which `onResume`
drops. Verified on the build before the intent fix, where an attempt still lost:
`(1/2)` at `13:57:04.513` and `(2/2)` at `13:57:06.055`, 1.5s apart with no pause
in between.

**The boot start itself can be dropped, and the re-assert cannot help.** One
boot in five measured: `Start proc ... for broadcast BootReceiver`, then
`START ... LauncherActivity` and the `SYSTEM_ALERT_WINDOW` allowance, and then
nothing - no `wm_create_activity`, no log line from the process at all, not even
the native side's first. Seven seconds later
`Killing ... (adj 975): empty #17`, alongside eight other processes killed the
same way. The boot was under load and the system logged
`Activity top resumed state loss timeout` and `Activity pause timeout` for the
previous home; the launch was lost in that, and the process was then reclaimed
as one with no components. There is no activity to re-assert from, so the
re-assert has nothing to offer here; the answer had to be a second start.

**`BootReceiver` looks again eight seconds later.** It records the boot in
shared preferences (`boot_at`, and `boot_retries = 0`), starts the wall, and
sets an alarm for `RETRY_DELAY_MS` (8s) carrying a `RETRY_START` broadcast to
itself. That retry compares `boot_at` with `resumed_at`, which
`MainActivity.onResume` writes on every resume: if the wall has been in the
foreground since the boot there is nothing to do and it says so
(`the wall came up <n>ms after the boot`), and if not it starts the wall again,
up to `RETRY_LIMIT` (2), rescheduling after each. The alarm is held by
`AlarmManager` rather than by the process, so it survives the process being
reclaimed - which is the whole failure it exists for. Verified on two real lost
starts: `the wall never came up after the boot; starting it again (1/2)`, then
`the wall came up 15430ms after the boot`; and `15689ms` in a later boot. The
alarm is due at `+8s` and the wall reached the foreground at `+15.4s`, so the
alarm itself fired several seconds late - `set` is inexact, and a device that is
still starting is the worst case for it.

**The retry can land in a process that has spent its event loop, and that used
to be the end of the app.** winit builds one `EventLoop` per process and refuses
a second (`EventLoop can't be recreated`), and a relaunch is handed to whatever
process is still cached rather than to a new one. What that left behind was not
a failed start but a dead shell: the activity was created, the native side gave
up, and the window neither drew nor closed. Nothing recovered it - not
`am start` from the shell, which found the same process each time:

```
14:44:19.847 START u0 {cmp=com.xhbl.xgview/.MainActivity} from uid 10122
14:44:19.887  7883  ERROR xgview: the viewer stopped
              error=cannot start the viewer: winit EventLoopError: EventLoop can't be recreated
14:44:27.705 START u0 {cmp=com.xhbl.xgview/.LauncherActivity} from uid 2000
14:44:27.754  7883  ERROR xgview: the viewer stopped            (the same, from the shell)
```

`run_android` now keeps a process-wide flag: a second `android_main` is logged
and the launch is handed to a fresh process through the `restartSoon` alarm the
panic fallback already uses, and the process exits either way. The exit is the
load-bearing half - a process that has spent its event loop cannot serve a
viewer however often it is asked - and the alarm is what brings the wall back
when it is not the top activity, which it usually is not when a launcher is in
front. Verified: a covered wall, then `am start`:

```
14:53:02.078  8736  the viewer has already been started in this process; it cannot be started again
14:53:02.078  8736  restarted 3 times within 10 minutes; leaving the viewer down
14:53:02.078  8736  no restart was scheduled; the next launch gets a process of its own
14:53:02.229  8843  marked this launch as a Vulkan attempt; the mark is cleared once the renderer is up
14:53:02.676  8843  the renderer came up on Vulkan; its attempt marker is cleared
```

Note that the restart budget was already spent and the recovery still happened:
the system restarts the process of a top activity that dies. The alarm covers
the other case.

**A failed start used to pin the box to the GL backend, which cannot start
here.** The attempt marker is written before a Vulkan attempt and is what sends
the next launch to GL - correct for a failed Vulkan attempt, wrong for a failed
*GL* one, because the marker is what chose GL. §9 has the measurement that makes
this fatal on this device: pinning wgpu to GL fails to start at all
(`WGPU error: Parent device is lost`). So one lost start - and the retry above
produces exactly those - was enough to pin the box to a backend that never comes
up, and every later launch chose GL because the marker was there, failed, and
left the marker behind.

How long that lasts is worth being exact about, because the first reading of it
was wrong. The marker is not permanent by design: `applyVulkanGate` drops it when
`Build.FINGERPRINT` or the app version changes (§19, "The attempt marker stopped
being permanent"). What made it stick here was that every install during this
work was the same version on the same ROM, so the escape hatch never fired. On a
box in the field the wall would stay down until the next release - recoverable,
and still unacceptable on a wall that has to come up on boot.

A failed GL start now drops the marker, so the next launch is Vulkan again. The
rule is `backend::failed_start_clears_marker` with the table and the invariant
beside the other two (`a failed start never leaves the next launch on GL`). A
device that alternates between the two backends is recoverable; one pinned to a
backend that cannot start is not. Verified on the stuck box: the launch after
the install still went to GL and failed, then

```
14:52:17.061  WARN xgview: the GL fallback could not start either; the next launch tries Vulkan again
```

and the next launch came up on Vulkan and drew all eight streams.

**The devices the marker exists for do not reach this rule.** It is worth
walking, because "a change to the fallback" is exactly where a device nobody has
in hand gets broken. The marker is there for §19's Adreno 506 and 512 on
Android 8.1 - Vulkan 1.0, a driver that is handed a device and loses it while
the first pipeline is built, and a GL driver that works - and for drivers the
version gate cannot name. Those devices answer `hasSystemFeature(
FEATURE_VULKAN_HARDWARE_VERSION, 0x401000)` with `false`, so they are behind the
gate and `decide` gives them `Gl(GlReason::Gate)`, which this rule does not
touch; a stale attempt marker under the gate is already dropped by
`Decision::clear_attempt_marker` before the question is asked. And what goes
wrong on them is a *panic* inside `create_render_pipeline`, caught by
`catch_unwind` and answered by `panic_action` - the other arm of the `match` in
`run_android`, which still keeps the marker so the next launch lands on GL.

The one cell that changes is "GL was chosen because of the marker, and GL could
not start". On those devices GL is the backend that works, so that cell is not
the expected outcome there; where it does happen the choice is one more Vulkan
attempt (one caught panic and a restart, capped at three in ten minutes) against
staying down for good.

**Measured on that device, 1.5.75.** The OPPO of §19 was put in front of the
work rather than reasoned about, and every claim above came out as stated:

- The gate answers first, as designed:
  `no Vulkan 1.1 on this device; the GL backend is marked for this launch` and
  `this device has no Vulkan 1.1; using the GL backend` - `Gl(GlReason::Gate)`,
  which the new rule does not match. Six channels at 15-22 fps on GL afterwards.
- `force-vulkan` still produces §19's sequence, unchanged: the panic is caught
  (`panicked wgpu error: Validation Error ... Parent device is lost`), the launch
  is marked, `the renderer panicked before it came up; the next launch uses the
  GL backend`, the process restarts and the wall is back on GL 5.2s later - with
  **no** `Fatal signal`, `Abort message` or backtrace from `libmonitor_android.so`
  anywhere in the log.
- The marker that attempt left behind never reaches the new rule either:
  `the version gate supersedes the previous attempt; its marker is cleared` is
  `Decision::clear_attempt_marker` doing what §19 says it does.

**A `HOME` press cannot be answered on this ROM, and that is worth knowing
before reading a log that looks like it was.** With the window armed, `HOME` gave
two attempts, both dropped by the system:

```
15:31:26.558  paused; shown=7924 graceLeft=51684 attempts=0
15:31:28.061  covered during boot; taking the foreground back (1/2)
15:31:28.065  START u0 {cmp=com.xhbl.xgview/.LauncherActivity} from uid 10138
15:31:28.071  W ActivityManager: Activity start request from 10138 stopped
15:31:29.575  covered during boot; taking the foreground back (2/2)
15:31:29.578  W ActivityManager: Activity start request from 10138 stopped
15:31:32.129  App Resumed - is running
```

The wall came back 2.5s after the last attempt with nothing else from us, so this
is the system returning to the previous activity - the same misreading §47
already records once. A `HOME` press puts the task into the stopped state, and a
start request from a task that is stopping is dropped rather than queued.

Covered by another application, the same build does answer, and on the first
attempt:

```
15:33:08.230  paused; shown=7769 graceLeft=52187 attempts=0
15:33:09.732  covered during boot; taking the foreground back (1/2)
15:33:10.299  App Resumed - is running
```

567ms, one attempt, and the resumed activity was the wall's rather than Settings'.
That is the case the mechanism exists for - a launcher or a media app starting
itself at boot - so the limitation on `HOME` costs nothing that was wanted, and
it is a second reason not to try to tell the two apart: on this ROM they are
distinguishable, and the distinction is exactly the one that works.

**ColorOS does not deliver `BOOT_COMPLETED` to an app that is not in its
autostart list, and the stopped flag is the reason.** Two boot tests on the OPPO
produced no `XGView.BootReceiver` line at all, with the wall down and the OPPO
launcher in front. What looked like two separate findings - the missing broadcast,
and a package that reported `stopped=true` again after the boot although it had
been launched (`stopped=false`) before the reboot - are one fact: the ROM
force-stops the app during boot when it is not whitelisted, and a stopped package
is excluded from every broadcast, this one included. An earlier reading of this
same measurement called the stopped-package exclusion a separate, ruled-out
cause. It was the cause.

Added to 手机管家 → 自启动 and rebooted from a clean `stopped=false`, the same
build comes up on its own:

```
15:45:21.862  Start proc 5084:com.xhbl.xgview/u0a138 for broadcast com.xhbl.xgview/.BootReceiver
15:45:22.095  START u0 {act=android.intent.action.MAIN cat=[android.intent.category.LAUNCHER]
              flg=0x34000000 pkg=com.xhbl.xgview cmp=com.xhbl.xgview/.LauncherActivity} from uid 10138
15:45:22.697  am_on_resume_called: [0,com.xhbl.xgview.MainActivity,LAUNCH_ACTIVITY]
15:45:22.826  am_activity_launch_time: [0,209187647,com.xhbl.xgview/.MainActivity,493,671]
```

835ms from the broadcast to `onResume`, no start refused, `stopped=false`
afterwards, nine channels on the hardware decoder at 15-21 fps. The retry alarm
fired once, eight seconds after the boot, and started nothing a second time:

```
u0a138:com.xhbl.xgview +5ms running, 1 wakeups, 1 alarms: *walarm*:com.xhbl.xgview.RETRY_START
```

One wakeup and no second `am_proc_start` is `retry` finding `resumedAt >= bootAt`
and standing down - the half of the mechanism that must not interfere, doing
nothing.

A boot test therefore needs two things that are easy to get wrong: launch the app
once after any `am force-stop`, which marks the package stopped, and check that
`stopped=false` holds immediately before the reboot. The flag the ROM sets during
boot is the same one, and until the broadcast fails there is nothing on the
outside that distinguishes the two.

**What this does not fix.** If the wall is not running at all - the earlier
snapshot of the same box had an empty `pidof com.xhbl.xgview` while Projectivy
was in front - then nothing here applies: that is a start that never happened
or a process that was killed afterwards, not a wall behind a launcher. The
`SYSTEM_ALERT_WINDOW` grant is also load-bearing for both paths: the log line
that proves the boot start was allowed at all is
`Background activity start for com.xhbl.xgview allowed because SYSTEM_ALERT_WINDOW permission is granted`.
Revoke it and the failure changes shape, from "covered" to "never started".

**Replacing the APK re-delivers `BOOT_COMPLETED`,** which is worth knowing
before reading a boot log taken after an install: `adb install -r` produced
`14:52:16.593 I/XGView.BootReceiver: received android.intent.action.BOOT_COMPLETED`
four minutes after the actual boot, and the wall came up from it. It is the
system giving a newly installed package the boot broadcast it missed, it is not
a bug in the receiver, and it means an update puts the wall back on screen by
itself.

## 48. A refused password was one of four failures wearing the same name

*Landed 2026-10-28, in 1.5.77.*

**The report was "the camera keeps reconnecting and the picture never comes
back".** The password in the form was wrong. What the tile said was
`reconnecting`, forever, and the log said `session failed` every thirty seconds
with the same line under it.

`CoreError::rtsp(...)` was carrying four different faults:

| Where it was built | What it meant |
| --- | --- |
| `rtsp.rs:1237` | the camera rejected the credentials, `401` |
| `rtsp.rs:1717` | the handshake timed out |
| `pipeline.rs:2188` | the picture stalled and the grace ran out |
| `pipeline.rs:2270` | no media arrived at all |

The line numbers are from the single `pipeline.rs` this was found in. 1.5.78 split
that file into a directory of seven; both stalls are in `pipeline/rtsp_session.rs`
now, one in `check_stall` and one where the wait runs out.

Nothing downstream could tell them apart, so nothing downstream could act
differently. `ReconnectPolicy::max_attempts` defaults to `0`, which means "retry
forever", so a rejected password was retried at the thirty-second ceiling for as
long as the viewer watched - and every attempt was logged the same way, with the
`401` buried in the message.

**It cost more than a spinner.** `talk_worker` read a plain `Rtsp` failure as the
camera refusing the *shape* of a call session, and reopened the picture's session
to carry the microphone on it instead. A camera with a wrong password refuses
that session too, so pressing the microphone blanked a picture that had been
fine.

**Failures carry a kind beside their message now** - `Auth`, `Refused`,
`Timeout`, `Unreachable`, `Protocol`, `Local` - and the channel acts on the kind
rather than on the text. `Auth` and `Local` stop it: the answer cannot change
with time, so the countdown would only delay the one line that says what is
wrong. Everything else is retried exactly as before.

The `Auth` message is carried without the `rtsp error: ` prefix the other
variants wear, because it is what the viewer reads on the tile and the tile shows
forty-six characters - `401 Unauthorized` has to be among them.

**Two things on the way back were wrong as well**, and both are older than this
change: neither could be reached until a channel could give up.

*Correcting the password reached nothing.* The plan a scheduler compares carried
the URL, the transport and the connection mode, but not the credentials, so an
edit produced no change, no `Activate`, and the channel kept the password it was
started with. What worked was a page turned away and back, because `Suspend`
drops the runtime and `Activate` builds a new one. The plan carries a fingerprint
of both logins now - a fingerprint and not the strings, because a plan is `Debug`
and lands in logs, and nothing reads the value, only whether it moved.

*The band that holds the last frame let go only on a sample from a session that
had produced a picture*, which a refused one never does. It stayed over the
failure panel for as long as the failure lasted, the one thing on the tile still
claiming that something was on its way. A channel that has given up lets go of
the frame: holding it is a promise.

## 49. Splitting seven files, and the five ways a scripted move lies

*Landed 2026-10-28, in 1.5.78 to 1.5.105.*

The refactor itself is recorded in `priv/docs/REFACTOR-PLAN.md`, which is kept in
the private repository rather than this one. What belongs here is what it cost.

**A move is only a move if nothing but position changed**, and the checks that
look like they prove it do not all do.

*The line multiset proves content, not order.* Sorting a function's lines into a
counter catches a lost line and says nothing about a reordered one - and order is
the whole of what `update` was. What works is to concatenate the new methods in
the order the caller invokes them and diff that against the old body: 733 lines
against 733, no difference, for the frame split.

*And the multiset is blind to an equal substitution.* It balances in total, and
only in total: a line dropped from one method and an identical line added to
another cancel, and the count comes back even with the code broken. The
`handle_keys` split read as seven lines missing and forty-six added - `});`,
three `return;`, `if typing {`, `if !nav_owns {`, `ctx.input_mut(|input| {` -
and the counter could say that the totals had moved and nothing about where
those seven had gone. Each was traced by hand to the method that now holds it.
A removed line is accounted for when it can be named where it went; the counter
is where the search starts, not where it ends.

*Filtering comments out of that check hides the damage.* A move script that
replaces identifiers does not know a comment from code, so `channels` became
`self.channels` inside a sentence - "Only the self.channels waiting out a
backoff care" - and inside an assertion message. Fifteen lines. The check that
would have caught it is the one that keeps comments in.

*Braces do not tell you where a block ends.* Counting `{` and `}` across a block
of Rust is fooled by a brace in a comment or a string, and `let keys =
ctx.input_mut(|input| { ... })` is a hundred and ten lines inside one call. What
works in this tree is the indentation of the closing line: a block opened at
eight spaces closes at exactly eight spaces plus a brace, and everything inside
is deeper. Assert that the block's own braces balance before writing anything.

*A block's start is its doc comment, and its end is the next block's start.* Cut
from the `fn` line and the previous block keeps the next one's `///`, which then
lands in the wrong file as a dangling doc comment - six of them, on the first
attempt at the pipeline split.

Two more that cost a round each. Anchors repeat: `if nav_owns {` appears at eight
spaces and again at sixteen inside a nested block, so a script must match the
whole line including its indentation. And a moved method needs `pub(super)` -
which is not a widening: a private method was visible to its module and
everything below it, and `pub(super)` from a child module says exactly that.

**The GUI split was the one that went cleanly**, because it moved methods between
files without touching a body: 132 methods, nothing missing, comments included.

**A modal is a payload, and being open is not a field.** Seven windows each
carried four fields - open, handoff, anchor, from - told apart by a suffix and
written out seven times. They are seven `Modal<T>` now, and `is_open()` is
`payload.is_some()`, so a window cannot say it is up while carrying nothing. The
two ends of every window - take the payload, draw it in a modal of a fixed width,
then put it back or close it and give the focus back - are one function, and what
is left in each window is the part in the middle.

That last one has a rule worth writing down, because it was got wrong twice: a
window that may still be **put back** copies its `from`, since it has to hand it
on to the next frame; whoever **gives the focus back** takes it. Taking it at the
top of a window that then decides to stay loses the button for the next frame,
and the focus never returns - which compiles, and looks like the window closing
correctly.

## 50. A seek was 750 ms because the range began in the wrong second

*Landed 2026-11-02, in 2.1.45, 2.1.46 and 2.1.47.*

**The notes said a seek inside a playlist cost 486 ms.** The viewer said the
drag felt slow. Both were right, and the difference was where the range began.

Frigate's `/vod` has two shapes of answer. A range that begins on a recording
segment's own boundary is served straight out of the file the recorder wrote. A
range that begins anywhere else has to be cut, and it is cut **whole**: every
fragment in it, not only the first. Measured on the box of 2026-11-02,
`cam_living_room`, ten-second segments, same minute, one `curl` per line:

| range begins | playlist | a fragment's first byte |
| --- | --- | --- |
| on a segment boundary | 159 ms | 115-164 ms |
| 5 s into a segment | 1034 ms | 467-591 ms |
| in the middle, 10 s range | 671 ms | 883-967 ms |

**The interface never asked for a boundary.** `range_for` took the timeline's own
span - `last.end - SPAN` - which is whatever moment the recording happened to
stop at. So the 486 ms in the design document was measured on a range that
happened to be aligned, and what shipped was the other row: 750 ms.

`range_from` moves a range's start back to the segment it falls in, and no
further back than the start of the stretch the moment is in - a range ends at the
first hole, so one that began on the far side of a hole would end before the
moment it was asked for. It is used by both ways a range is asked for: the
timeline's span, and the ten minutes around a moment outside it.

Measured through `vod_play`, ask to first picture, software decode:

| range start | before | after |
| --- | --- | --- |
| on a boundary | 486 ms | 486 ms |
| 5 s into a segment | 762 ms | 486 ms |

**That left about 400 ms, and it was the fragment.** Not the request - the whole
read: the seek's horizon is four seconds back from the moment, so the session
reads roughly a quarter of a fragment before it can decode anything.

So the timeline now says where the finger is while it is still there. A press
sends the moment, each move that changes it sends the moment, and the session -
which is holding the picture still and has nothing else to do - fetches the
fragment under the finger into memory on a task of its own. When the finger is
let go of, the seek finds the bytes in hand.

It is the fragment under the finger, not the one next to the one playing. A
neighbour is right only for a nudge of one fragment's worth; a viewer sweeping a
ten-minute strip names a dozen fragments on the way, and the one that matters is
the one it stops on.

| | no hint | with hint |
| --- | --- | --- |
| range on a boundary | 507-510 ms | 407-431 ms |
| range 5 s into a segment | 652-744 ms | 373-374 ms |

**The gain is smaller than the download it removes, and steadier.** With a
hardware decoder the same runs came out 388-451 ms and 308-314 ms: the hint's
numbers barely move between runs, because nothing in them depends on the box or
the LAN any more.

**And then the horizon turned out to be the wrong shape.** `SEEK_HORIZON` was
four seconds of guesswork - "keyframes are about two seconds apart, so four is
safe" - and what it bought was four seconds of pictures decoded and thrown away.
The fragment already says which samples are keyframes: `trun`'s per-sample flags
carry it, and `MseSample::keyframe` has it. So a seek now starts at the **last
keyframe at or before the moment asked for**, which is the least work that still
decodes, and there is no constant left to be wrong.

That was worth more than either of the other two changes:

| ask to first picture | |
| --- | --- |
| range began mid-segment, no hint | 750 ms |
| range on a boundary, no hint | 486 ms |
| and the finger's hint | 407-435 ms |
| and starting at the keyframe | **185-192 ms** |

A jump without a hint came out 231-358 ms - the same keyframe start, with the
fragment still to fetch. The landing is exact (asked for `1793642208`, first
picture `1793642208.0129`), a jump backwards lands on its moment too, and the
pace after it is still 1:1.

**What is left is not the decode any more.** A seek that crosses into another
range is 1.7-1.8 s, and nearly all of it is starting a session: a playlist
request, then a 1.2 KB init segment the box spends 60-350 ms generating, then
the first fragment. Nothing decodes until the whole fragment has arrived -
`complete_groups` wants a `moof` and its `mdat` together - so the first picture
waits out the whole download. Parsing the `moof` and emitting samples as their
bytes arrive is the next thing that would move, and it is a change to the
parser rather than to the clock.

**The trap worth keeping.** `watch::Receiver::changed` marks the value as seen,
so `has_changed` straight after it is false. The first version asked
`has_changed` inside `take_hint`, which meant the hint that had just woken the
session was the one hint thrown away - and the measurement came out 100 ms
better instead of 300, which is what sent me looking. `take_hint` now remembers
the moment it acted on, and the hold starts that memory empty: the last drag's
last word is not where this finger is.

Two smaller things. A prefetch task is abandoned rather than left to finish when
the finger moves on, so a sweep across the strip is one request at a time. And
`ahead` is boxed: `Recording`'s playlist variant was already near the size at
which clippy starts asking, and an empty field should not decide how large the
whole enum is.

## 51. A login cost a second, and every session paid for it again

*Landed 2026-11-02, in 2.1.43.*

**A session that starts a recording took 1.05 s to its first picture, and 952 ms
of it was a login.** The box hashes the password on the way in, which is most of
a second on a NAS that is also recording eight cameras - and Frigate's answer to
it is a token that lasts a day.

It was being paid twice. `FrigateClient` logs in to read the playlist, keeps the
token for its own requests, and then hands the session a playlist and nothing
else. The session started with no token, asked for the init segment, was told
`401`, logged in again - and did the same on every range change, because a new
range is a new session. Entering a recording and every drag that left the range
each paid it.

**The measurement lied first.** Three logins in a row, one `curl` per line, came
out 700-960 ms; then two on one connection came out 46 ms and 14 ms. Frigate
evidently keeps the credential check warm for a moment, and the cheap pair was
the one that stuck in my head - the note "the login is 14 ms, not the problem"
was written and nearly believed. What settled it was instrumenting the session:
`401` at 43.97 ms, login done at 996.34 ms, first byte of the init at 1.09 s.
The 952 ms is real, and it is the first login after a gap that costs it.

`LOGINS` is now a map from (address, account) to token, filled by every login
this process makes - the client's, the WebSocket's, and the one a `401` forces -
and consulted before any of them asks again. Keyed by account as well as address,
because two accounts on one box are two tokens with different rights.

Three rules keep it honest:

* **A `401` with a cached token means the box withdrew it**, not that the account
  is wrong: the entry is dropped, one login is made, and the request goes out
  once more. Without that, a token that expired after a day would refuse every
  request until the process restarted.
* **The import forgets it first.** The import is where a viewer's password is
  checked, and a token minted with the old password would answer "fine" to a new
  and wrong one.
* **A box with authentication switched off never makes one**, so nothing is sent
  that it did not ask for - which is why the session still asks without a token
  in the first place.

| | before | after |
| --- | --- | --- |
| a session's start, to first picture | 1.05 s | 0.11-0.15 s |
| the whole way in, first of the process | ~1.9 s | 1.01-1.34 s |
| the whole way in, after that | ~1.9 s | ~0.3 s |
| a drag that leaves the range | 1.7-1.8 s | 1.0-1.15 s |

**What is left in a range change is the init segment**, and the obvious fix for
it does not work: asking for the init and the first fragment **at the same time**
is three times slower. Measured over eight fresh ranges, alternating, wall clock
until both were in hand: **210 ms serial against 615 ms concurrent**. The box
appears to generate the range once per request, so two requests generate it
twice. Recorded here so it is not tried again.

## 52. The range is read while the finger is still on the timeline

*Landed 2026-11-02, in 2.1.47.*

A drag that leaves the range the channel holds needs another playlist - one
request, about **283 ms** on the box of 2026-11-02. It was asked for when the
finger was let go of, so it sat between the viewer and the picture: the drag
cost the request *and* the session that followed it.

The finger says where it is going long before it stops. So the timeline now
reads that range as soon as the finger leaves the one playing, and keeps the
answer. Nothing moves while it waits: what is on screen is still the stretch
being left, and the viewer may still be holding. On release the answer is
already there and the session starts at once.

| a drag that leaves the range | |
| --- | --- |
| before | 283 ms of playlist, then 511-565 ms of session |
| after | 511-565 ms of session |

Three details make it work:

* **One range at a time.** A finger sweeping the strip asks again only once it
  has left the range it already asked for, which on a ten-minute timeline is a
  request per ten minutes of travel rather than one per frame. The window is
  also what a request is keyed by, so a finger moving inside it asks for
  nothing.
* **A seek waiting for it is not sent again.** If the finger is lifted while the
  answer is still on its way, the seek records the moment it wants and the
  answer makes the seek - one request, not two. That is `Playback::awaiting`.
* **The range the session already holds is checked first.** A drag that leaves
  and comes back must jump inside the session it has, not start the range it
  read on the way out: the check for "the playlist covers this moment" comes
  before the check for "a range was read ahead of it".

What is left of a far drag is the session itself - init segment, first fragment,
decode - and that is the same 511-565 ms whether the drag crossed one range or
five.

## 53. A hiccup cost ten minutes, because the channel reopened what it was asked for

*Landed 2026-11-02, in 2.1.44.*

A recording that broke part-way through was reopened from the endpoint it was
opened with: for a playlist, that is its **first fragment**. The range is ten
minutes wide, so a dropped connection put the viewer back at the start of it and
made them watch the same stretch again. It was also the reason the range was ten
minutes and not an hour - the width of the range was the size of the rewind.

**What the channel had, and did not use, was the picture.** The frame store
holds the newest frame of every channel, and a recording's frame carries the
moment it is of. That is where the viewer had got to, and it is what the next
attempt is told to play from.

It is told as a **jump** rather than as the endpoint's `begin`. A session takes
its `begin` from the endpoint and then reads the control for a jump, and the
jump wins - deliberately, so that a seek asked for the instant playback opens is
not lost. A resume set as `begin` would therefore be overridden by any seek the
viewer had made before the failure, which is the very thing being fixed: after
watching on from a drag, the leftover jump *is* the start of the stretch they
watched. A jump counts, so the channel's is newer than theirs. A window has no
fragments to move between, so it is told where to begin instead - the session
re-reads the window and skips to that moment.

**The guard is that the attempt published something.** One that failed before its
first frame leaves the frame of the recording *before* this one on the channel,
and resuming from it would be resuming from another recording. That is the same
condition the RTSP→MSE fallback already uses, for the same reason.

What this does not do: it does not make a *seek* survive a failure. The resume
point is the last picture, not the last place asked for - and if a drag was in
flight when the session died, the drag is lost and the picture comes back where
it was. That window is a few milliseconds wide, and the alternative is a
guaranteed ten-minute rewind.

**What it does not unlock, now that it has been measured.** The obvious next
move is a wider range - a failure no longer costs one - and the box turns out to
be willing: a **one-hour** playlist came back in 65-84 ms, 10.8 KB, 324
fragments, with no process started and the box's CPU unchanged at 46.9%; a
fragment from the middle of that hour is served in 38-76 ms, the same as one
from a ten-minute range.

It would buy nothing. The range is not set by `WINDOW` - it is set by the
timeline (`range_for` asks for the stretch the timeline shows, `SPAN` = 600),
and the timeline is ten minutes wide because an hour across that strip is three
seconds to a pixel, too coarse to aim a scrub with. A viewer cannot point at
anything outside the ten minutes on screen, so a range that reaches further is a
range nobody asks for. A wider range waits for the timeline to learn zoom
levels, and that is a different piece of work.

## 54. The timeline learns to be wider than ten minutes

*Landed 2026-11-02, in 2.1.47.*

The strip was ten minutes wide and could not be changed. Two things had put it
there: an hour across it is three seconds to a pixel, too coarse to aim a scrub
with - and, until §53, the width of the strip was also the width of a range, and
a range was what a dropped connection cost.

The second reason is gone. The first one is what the levels are for: **ten
minutes, half an hour, an hour**, cycled by a right press on the strip. Ten is
still where it starts, because that is what a scrub can be aimed at; the wider
ones are for finding something older.

A wider strip asks for a wider range - `range_for` and `range_start` take the
width the timeline is showing rather than a constant, so the range and the strip
are the same stretch at every level. That is only sensible because the box
serves it: a one-hour playlist measured 65-84 ms with no process started (§53).

**The zoom exposed a bug the fixed width had been hiding.** The strip was drawn
from `last.end - span` to `last.end` and set once, when playback opened - so a
scrub into the recording's history left the cursor pinned against the left edge
with the picture somewhere off the strip. The strip now ends a quarter of a
width past the moment being watched, and is re-drawn on every seek: at the
newest part of a recording that is still its end, and back in the history the
cursor sits three quarters across, with somewhere to scrub to on either side.

**A press is the left button's, and that had to be said twice.** `track_tap` read
`pointer.any_pressed()` and the timeline read `pointer.any_down()`, so a right
press would have widened the strip *and* started a hold, and its release would
have counted as a tap and taken the strip away. Both now ask for
`PointerButton::Primary` - which a touch also is, so nothing else changes.

Not watched on screen: the levels, the anchoring and the right press are
unit-tested where they are arithmetic (`extent`, `next_zoom`), and the rest is
plumbing.

## 55. The timeline reaches further back than an hour

*Landed 2026-11-02, in 2.1.48.*

The plan has six widths for the strip - two minutes, ten, an hour, six hours, a
day, and a day per row - and the code had three. The sixth is the plan's
calendar: a row per day, fed by `/api/recordings/summary`, which is a different
picture rather than a wider strip. The other five are the same strip at
different widths, and they are what this adds.

**The discovery that shaped it: the box will not answer a wide range.** A
playlist for two hours is served, one for two and a half is served, and one for
**three hours is `503`** - twice, with nginx's own error page. Yesterday's note
that "the server does not mind how wide a range is" was measured on an hour and
generalised too far; it is corrected.

So the strip and the range stop being the same number. `RANGE_CAP` is two hours:
a strip six hours wide still asks for at most two hours around the moment pointed
at. What that costs is honest and unavoidable - a wider strip means more drags
land outside the range, and one of those is a session (511-565 ms) rather than a
fragment (185 ms). That is the price of the wide levels, and the reason they are
for finding something rather than for watching.

**And the segment list is read on demand.** The strip is drawn inside what has
been read, so a wider level does not show more - it shows the same hour
stretched. `older_window` says what is missing: where the strip would begin if
the list reached that far back, up to the oldest segment held. One request for
the whole stretch, because a day of segments is 1.7 MB and 744 ms and asking for
it a level at a time would be the same bytes in five requests.

**A failed read is not an empty stretch.** The camera answering "nothing was
recorded there" and the camera not answering at all look the same if both are an
empty vector - and the first should stop the strip from widening, while the
second must not. So the answer is an `Option`, and only `Some(empty)` sets the
floor the strip stops at.

## 56. The timeline becomes a calendar

*Landed 2026-11-02, in 2.1.49.*

The plan's sixth width is not a width: a row per day, which is a different
picture of the same recording. It is what answers "which night was that" rather
than "what time was that", and it is now the step after a day-wide strip on the
right press.

**The days come from `/api/recordings/summary`**, which lists only the days that
hold something - three of them on the box of 2026-11-02 - so the calendar fills
the quiet days in itself: a calendar with holes in it cannot be aimed at.

**Day boundaries are walked, not computed.** An hour at a time through
`blackout::local_at`, because a day is not always 86400 seconds - a clock that
goes forward or back makes one 23 or 25 hours long - and the walk is the only
thing in the program that knows the local rules. The first moment of a day it
meets is that day's start, within an hour of midnight, which is as close as the
strip that follows needs.

**A day is a touch target**, so the strip shows as many as fit at the plan's 44
points each and no fewer than one - the newest, because a calendar ends today.

**Picking a day reads it before going to it.** What is held is an hour around
where the viewer was, and a seek can only land where the list reaches, so the
day's own segments are read first (an hour either side, 25 hours in all); when
they arrive the strip becomes that day and the picture goes to its first moment.

**Two things went wrong while wiring it, both worth keeping.**

- Picking a *quiet* day left the "go to this day" mark set for ever, because the
  answer that would have cleared it never came - and every later pick was
  refused by the guard that stops two picks at once. The answer now carries the
  window it was asked for, so the pick can be finished with whether it found
  anything or not.
- The strip came out as the seven hours the list happened to hold rather than the
  day. `extent` anchors a strip a quarter of a width past the moment it is given,
  so a day anchored on its *first* moment is eighteen hours before midnight and
  six after it - and `start_seek` then re-anchored on the seek target and cut it
  down again. A picked day is now anchored on its **end**, and a seek no longer
  re-anchors a strip that already holds its target.

**The entry was missing, and that was the first thing asked of it.** The widths
were reached by a right press on the strip and nothing on screen said so; the
day level inherited the same silence. A button at the strip's leading end,
saying what it is showing - `2m`, `10m`, `1h`, `6h`, `24h`, `1d` - and walking
the ladder on a press. Symbols rather than words, so the one control on the
timeline needs no translation, and the right press is kept as a mouse's shortcut
to the same walk.

**It did not stay there.** §57 moved it to the bar, where a control is a widget
and the remote can reach it; the words went with it, and the ladder is walked by
a double-headed arrow instead. What is left of it here is the reasoning, which
holds either way: the entry had to be visible.

Not watched on screen: the bands, their labels, the button and the press are
arithmetic and plumbing that compiles and is tested where it is arithmetic.
Whether a band is where the finger thinks it is has not been seen.

## 57. A recording gets its own bar, and the bar learns to wrap

*Landed 2026-11-02, in 2.1.49.*

**The playback view had no controls at all.** Entering a recording swapped the
picture and drew a timeline, and the bar above it was still the live bar: the
quarter turn, the picture fit, the sound switch - with the microphone and the
way in taken away. There was no pause. A viewer could drag the strip and watch,
and that was the whole vocabulary.

The plan's row is five controls - back ten seconds, play, forward ten, the speed
and the way out - and it has never been built. What it did not have room for is
what this adds: **the two event jumps and the timeline's width**, alongside the
quarter turn and the sound switch that are already there.

| live | a recording |
| --- | --- |
| quarter turn (portrait) | quarter turn (portrait) |
| picture fit | back ten seconds |
| sound | play / pause |
| microphone | forward ten seconds |
| the way in | the event before |
| | the event after |
| | how wide the timeline is |
| | sound |
| | back to the camera |

**Nine is more than the bar was built for**, and it is more than a phone can hold
in one line: 44 x 9 + 8 x 8 + 12 is 472 points, and a phone in portrait has 363
for the panel. So `layout` wraps the controls onto as many lines as they need and
the panel deepens by a row for each. Greedy, breaking where the next control
would not fit - not balanced, because balancing moves a control the viewer has
just learned the place of every time one is added.

**The width control went onto the bar, and that was the point of it.** It was a
chip drawn on the strip: 38 by 22 points, a third of a touch target, and - the
part that mattered - not a widget. It answered a raw pointer press and nothing
else. A control on the bar is `icons::button_in`, which is focusable, draws the
ring and answers the confirm key, so the one thing the timeline most needed -
being reachable without a drag - comes with the move rather than after it.

**The words went.** The chip said `10m` or `1d`; a shape says it without a
translation and without a font that has to carry digits at nine points. The
shapes are the ones every camera app draws, taken from a Synology screenshot and
then redrawn by hand:

* **A step** is a ring open on the side the arrow has come from, with a **double
  arrowhead** riding its top - two chevrons, which is what separates "ten
  seconds" from "one event" at a glance - and the number inside it.
* **An event** is a ring open at the bottom corner, ended by a single
  **corner-shaped head** - two bars meeting at a right angle, pointing down and
  out - with an exclamation mark inside.
* **The width** is two open rings facing each other with a double-headed arrow
  through them: a link that can be pulled apart, rather than an arrow alone.
* **Back to the camera** is a video camera, body and lens. The button switches
  the view to the camera as it is now, so the camera is the picture - there is
  nothing inside it to say it is recording.
* **The way in** - the live bar's recordings button - is a screen with the play
  mark in it: something to open rather than a clock to read. It carries no ring
  and no hands, so it cannot be mistaken for a timer, a schedule, or one of the
  buttons that step through a recording once it is open.

The digits are **drawn, not typed**: a `1` with a flag and a nought that is a
superellipse rather than an ellipse - a bold sans-serif nought - in the ring's
own weight and turned with the picture. A font's digits would be a different
weight from the ring they sit in, and which font is a matter of the target.

The five that carry something inside get a fifth more of the button than a plain
shape (`glyph * 1.15`): their drawing fills less of its own square - a ring, not
a full-width stroke - and the digits need room. At the plain half the ring is a
dozen points across and there is no room for what tells one from another.

They were rendered to a PNG beside the code and looked at before being believed,
which is how the first heads went from ticks to arrows.

**The events come from `/api/events`**, asked for over the stretch the timeline
shows: 124 ms and 2.7 KB for three of them on the box of 2026-11-02, without
thumbnails. Only the moments are kept - a mark is its moment - and they are drawn
on the strip as amber ticks between the blue stretches and the cyan cursor. Three
colours, three meanings: where something was recorded, where something happened,
and where the picture is.

**A step while the picture is held had to be taught to the session.** A seek was
taken at the top of the read loop and between two samples, and a held session
sits in a block that only watched for the hold being let go. So a jump asked for
while paused waited for the resume, and the frame the viewer asked for arrived
together with the recording carrying on from it. The hold now watches the jumps
too: a jump is a step, the loop takes it, publishes the one sample it lands on,
and goes back to holding.

Not watched on screen: the nine controls, the wrapping, the icons at 44 points
and the ticks are arithmetic and plumbing. The shapes were looked at as a
rendering, not on the wall.

## 58. The timeline becomes a strip that moves under a cursor

*Landed 2026-11-03, in 2.1.50, and carried on in 2.1.51.*

Seven changes, and five of them are one idea: **the cursor is the still point.**
Until now the strip was a picture of a stretch of recording and the cursor moved
along it, which meant that a drag had two meanings - move the cursor, or move
what the cursor looks at - and that the timeline could never be wider than what
the eye could aim at.

**The cursor is now the middle of the row and never moves; the strip slides.**
A drag pushes the strip, and what it brings under the cursor is where playback
will be when the finger lifts. The window is always the width being shown,
centred on the cursor: `window_of` is the whole of it, and the `span` field that
used to be re-anchored by every seek is gone. Two consequences fell out of it:

* A seek no longer re-anchors anything. There is nothing to re-anchor.
* The strip runs off the ends of the recording, and that is right: at the first
  minute of a day's recording half the strip is empty, and an empty half is
  honest. The *cursor* is held inside the recording (`clamp_centre`), so it
  cannot be dragged into nothing.

**The bar is twelve controls**, in the order a viewer reaches for them: play,
speed, the two event jumps, the two ten-second steps, zoom in, zoom out, the
calendar, the picture fit, the sound, and the way out. On a phone held upright
they are two lines - the picture's controls, then the timeline's - and one line
everywhere else: a wide picture, and a turned one. Turned, the strip runs down
the screen's long side and twelve fit in that; a second line there would be a
second column beside the picture. The break is the bar's own, not a width's: a
greedy fill on a wide picture would put the date next to the events, and the two
lines mean something.

**The quarter turn is not a recording's control.** It belongs to the live
picture: a recording is the same length whichever way up it is drawn, and the
button would sit beside play and pause, where a mis-press costs the picture
rather than turning it.

**Forty points, six apart**, where the plan said forty-four and eight. Six have
to stand in one line on a phone held upright, and 6 x 40 + 5 x 6 + 12 is 282 in
the 363 a 411-wide picture leaves - 318 with the margins, which is what a
320-wide screen has. At forty-four they would not fit, and the alternative is
three lines on a phone, which is a panel deeper than the picture. The plan's
forty-four was a touch target chosen for a bar of five; twelve controls is a
different problem.

**And four points of the panel's own around them**: a control flush with the
rounded corner reads as clipped by it. At the far edge always, and at the docked
edge only when nothing is under the controls - a timeline brings its own inset,
and with a row under them the panel's edge is the row's. So a bar with no
timeline is four deeper than its controls, and one with a timeline is four deeper
at the top and not at the bottom.

**Three apart between the lines, where six is the gap along one.** The two lines
are two halves of one panel and read as a block, so they sit closer to each other
than the controls within a line do. The line itself is forty-four deep - a
forty-point control with a point above and below it - so what a viewer sees
between two lines is seven points, half of the fourteen that forty-eight-point
lines with six between them left. And **each line is centred in the panel**: with
a timeline under it the panel is as wide as the picture, and a line of controls
pushed against one end of that reads as belonging to that end.

**The zoom is two buttons and the calendar a third.** The ladder is fixed and its
ends are ends: two buttons that wrapped would make "one more step of detail"
mean "back to the coarsest". And the calendar is not a width of the strip - it is
a different picture of the same recording - so it has its own control rather than
the end of the ladder, which is what it had been.

**Speed is the one control that carries a word.** `1x`, `2x`, `4x`: a picture of
a fast-forward cannot say which. The session takes the rate through the control
channel and divides the wall clock by it, so the picture advances two or four
seconds per second. **The sound is left out of anything but one** - a recording's
audio is decoded as it arrives and there is nothing here that could resample it,
so at two times the picture would run ahead of the sound and the two would never
meet again. A silent fast-forward is the honest half of a speed control.

**The range stopped following the strip.** The playlist a session is opened on used
to be as wide as the strip was drawn, because a seek was a pointer press and what
could be pointed at was what one session had to hold. The strip slides now, so
that equation is wrong: at ten minutes the range was ten minutes, and a drag
longer than five left it - a session, not a fragment. Every seek and the way into
a recording now ask for the widest range the box serves, two hours, centred on the
moment. Measured on the box of 2026-11-03: two hours is 148-151 ms and 16-21 KB of
playlist, against 129-218 ms for one hour and 101-150 ms for ten minutes, so the
extra hour is nearly free and a drag has an hour either way before it costs
anything.

What this does not fix is a strip drawn wider than two hours: at the widest levels
the strip still shows more than one range, and a drag there is still a session.
That is the box's limit - three hours answers `503` - and not something the
interface can arrange.

**The strip is as long as the recording, not as long as the last read.** Three
things were bounding it, and none of them was the recording:

* `clamp_centre` held the cursor inside the *segment list*, which is what has been
  asked for rather than what exists. A drag at ten minutes stopped after an hour,
  and at a day's width it stopped with a band of nothing on the left that the
  finger could not push out of. The lower bound is `oldest` now - the moment a
  read said the recording begins - and there is no bound at all until a read has
  said it.
* `older_window` asked back to a quarter of the strip before the cursor rather
  than to its own left edge, so the leftmost quarter was never read at all: at a
  day's width, six hours that no request had ever named. It asks for the strip's
  left edge now, and it is asked for while the finger is still down - half a
  strip before the cursor reaches the end of what was read, rather than after it.
* `seek` snapped to `nearest` of what the list held, so a target outside it became
  the list's edge. A target outside the list now reads the list around it and
  comes back - `to_seek`, the same way a picked day is waited for - and the cursor
  waits where the finger left it meanwhile.

**A read that found nothing does not always mark the beginning.** `oldest` was
set to the first segment whenever a read came back empty - but a read centred on
a moment says nothing about the stretch between that moment and the list, and
marking it there put a wall in the timeline the viewer could not see or argue
with. Only a read that ends where the list begins says where the recording does.

**And a jump is a jump.** The events list is the stretch the strip was showing,
so the two event buttons could only find events inside it - an event one session
away was "no event that way". A press that finds nothing now reads a day of events
and makes the jump when they arrive; if the event is beyond the segment list, the
seek above reads that too. Two reads, one press, and the picture ends up where the
event was.

**A drag shows itself while it happens.** It did not, and the reason was an
ordering: `centre_of` asked the frame store first, and the frame store always has
an answer while a recording plays - so the strip was drawn from the picture the
drag began from until the finger lifted, and the finger saw nothing move. The
finger now comes first, then the seek that has not arrived, then the picture.
`timeline_input` runs before `draw_timeline` in the same frame, so the strip a
viewer sees is the one their finger has just left it at.

**Two fingers over the strip are the strip's.** A pinch is a width, not a place:
it walks the same ladder the zoom buttons do, and the picture keeps the window it
has - the wall asks `timeline_row` before it gives a pinch to the picture, the way
it already asks whether a gesture was made over a panel. A pinch arrives as a
ratio per frame rather than as a distance, so the ratios multiply and a step is
taken each time they have doubled or halved; the rest is carried. A pinch that
begins after a finger is already down does not also drag: the strip waits where it
was until the fingers are gone.

**The times are above the strip and the moment below it.** Above, a step a clock
shows - fifteen seconds at the closest width, two hours at the widest, chosen by
`tick_step` so that about six labels fit. Below, the moment under the cursor to
the second, which is the one thing a viewer scrubbing to an event actually needs
to read.

**The panel sits closer to the edge on a wide picture**: twelve points where it
was twenty-four, on a wide picture and on a turned one. There the panel is over
the picture, and every point of margin is picture given away; a phone held upright
keeps the twenty-four, because there the panel sits in the black under the
picture and there is nothing to give away. The margin *along* the strip does not
change - that one keeps the bar clear of the band a touch screen's own gesture
navigation claims along the screen's edge, and twelve points would be inside it.

**And they turn with the picture.** A turned picture carries a strip that runs
down the screen, so `across(t)` - a fraction of the way from the picture's top of
the row to its bottom - is the whole of the geometry: down the screen for a
picture as it arrives, right to left for one drawn turned. The two orientations
are the same drawing, and the words are written turned rather than left out - a
`TextShape` with its angle set, which is the same bargain `icons::label_in`
makes.

**Events are stretches of colour, not marks above the strip**: the same band as
the recording, in the warning colour, so the strip reads as "recorded, and here
is what happened in it". Which is also why they are read as spans now - `/api/events`
answers a start and an end, and an event still going has no end, so it is given
one second.

**A remote can now work the strip.** Down from the controls puts the focus on it,
left and right walk it, and Up leaves. The step is a twentieth of the width being
shown, so an arrow is "a little further" at every level, and a held arrow
accelerates - four times after half a second, sixteen after one and a half. The
keys are read by the strip itself rather than through the navigation layer,
because the strip is not one of the bar's controls: it is the thing they operate.

**A tap that moves nothing no longer seeks.** It used to drop the open response
and fetch the fragment again - 300 ms for a picture that was already on screen.

Not watched on screen: the twelve controls, the two lines, the ticks, the stamp
and the sliding are arithmetic and plumbing. The one thing that was looked at is
the icons, rendered to a PNG beside the code.

## 59. The strip's upper edge becomes a ruler

*Landed 2026-11-03, in 2.1.51.*

The times above the strip named six moments and nothing said where a moment
between two of them fell. **A tick now stands at every moment a label names, and
a shorter one halfway between**, so the eye carries a time from the top down to
the band instead of guessing at the space in between - and the half hour, which
had neither a label nor a mark, has a mark.

* **The step is the labels' own**, halved: `ruler_step` is `tick_step / 2`, and a
  test asserts the halving is exact at every width in `ZOOMS` - the label step is
  a clock's step, so half of it has to be one too, or a tick lands off the grid
  the labels are on.
* **Long six points, short three**, standing out of the band's upper edge into
  the gap under the times. They are `GRID_LINE` at 0.8 and 0.45: the long one as
  bright as a label, the short one dim enough to be a division rather than a
  second time.
* **The row's four bands are named constants now** - `TIME_ROW` 0.115,
  `BAND_ROW` 0.48, `BAND` 10, `TICK`, `TICK_MINOR`, `TIME_SIZE` - because the
  first cut put the band back at 0.42 and the six-point ticks reached a point
  into the labels. Nothing but arithmetic catches that: the row is
  `TIMELINE` 58 less the panel's `PAD` 6, so it is 52 deep and the times end at
  13.0 where the ticks began at 11.9. A test now asserts the tick ends above the
  times and the band is inside the row.
* **Turned, the upper edge is the row's right side.** `across` already says so,
  so the ticks stand out toward `across(0)` and the labels run down the screen
  turned, as they did.

**A tick drawn as a diagonal leans.** The first cut made a point-wide tick by
moving its two ends half a point apart *along* the strip - which is a diagonal,
and at six points long it leans about ten degrees. Nothing about the code reads
wrong; it is a stroke that is asked to be a width and a line at the same time.
Both ends now share the place along the strip and the stroke is the width, and
`tick_ends` is a function so a test can say so: the ends differ only across the
row.

**And the strip is a track, not a band.** Where nothing was recorded the strip
was the picture showing through, so a hole in a recording and the end of the
recording looked the same - and on the box's own timeline the empty stretch is
the hatched part, which is the one thing the eye needs to tell "no recording"
from "not much recording". `theme::TRACK` - a shade above `PANEL`, well below the
band - is now drawn across the whole window first, and the recorded stretches sit
in it. So a gap reads as empty track, and so does the time before the first
recording and after the last, where the strip runs off the ends of what exists.

**The step is the strip's, not a fixed six.** `tick_step` asked for `span / 6`
and nothing else, which had two faults at the ends of the ladder: at two minutes
a label every thirty seconds still read `HH:MM`, so `14:30` stood there twice;
and a day on a wide screen still showed six labels across sixteen hundred points,
three hours apart. The count now comes from the room - `labels_across` measures a
label with the painter rather than assuming a width, gives up half of one at each
end because a label is centred on its moment, and `tick_step(span, labels)` takes
the finest clock step that fits. **A step under a minute names the second**, and
because that label is wider the step is chosen a second time at that width - so a
day on a 1920-point strip is now an hour a label, 24 of them where it was eight,
and the closest width is 24 labels five seconds apart.

Two consequences worth naming:

* The ladder gained 14 400 seconds. Six labels over a day want four hours, and
  between three and six there was nothing - so a narrow strip fell to six hours
  and four labels, leaving two of its six slots empty.
* `ruler_step` divides now rather than halves. Halving 300 seconds is 150, which
  is not a time a clock shows; the rule is the finest step *on the ladder* that
  divides a label's own, which makes 300 five one-minute ticks, and never more
  than five to a label.

All three came back from the screen the same day, which is the point of saying
so: a lean, a floating band and a time written twice are not things arithmetic
catches. The tests written after them only hold the ground they were given.

## 60. The timeline, read twice

*Landed 2026-11-03, in 2.1.51.*

Asked to read the strip's code again, twice over. Six things came out of it, and
five are one shape: **a rule that was true while the cursor was pinned to what
had been read, and is not true now that it can walk into a history nobody has
read.** Each is a line that reads fine on its own.

**A jump read the day before the newest recording, not the day around the
moment.** `jump_event` asked for `[last.end - DAY, last.end]`, which is the right
day when the viewer is near the present and the wrong one when they are three
days back - the list would hold nothing on the right side of the cursor, and the
button would say "no event that way" over a stretch full of them. It asks for a
day on the side the jump is going now, anchored on the moment on screen.

**A jump started a paused recording.** `seek`'s fragment branch lets go of the
hold - it has to, the jump is already in the session's hand - and only
`move_to` put it back. The step buttons went through `move_to`; the event buttons
did not. Both do now.

**A tap on the strip resumed a paused picture.** `end_scrub` unheld the channel
unconditionally, including the two paths that seek nothing: the finger lifted
with nothing under it, and the tap that moved the strip not at all. A viewer who
pauses and then touches the strip means to look at it. `release_hold` gives the
channel the hold it had.

**The right press dead-ended at the closest width.** It was the mouse's only way
to the widths - there is no wheel on the strip - and it stepped finer and
stopped. The two buttons on the bar are a pair and their ends are ends; a right
press has no partner, so it cycles. Both go through `set_zoom` now.

**A drag into unread history asked for a playlist every frame.** `window_at`
answers with the *nearest* stretch when the moment is not in the list at all, and
the read-ahead took that window as the moment's own: it stored it, the next frame
found the moment still uncovered, and asked again. One request a frame for a
range the finger had already left. The read-ahead refuses a window that does not
hold the moment - which also stops a drag through a hole from asking every frame,
a fault that was there before the cursor was let loose.

**And coming back from the calendar left the day-wide strip half unread.**
`toggle_calendar` set the width and read the events, but not the list, so the day
before the one that was picked was a band of empty track until something else
asked. It goes through `set_zoom`, which reads both.

Nothing here is measured: it is arithmetic read a second time, and the tests that
hold it are `a_wider_strip_reads_the_list_it_needs`,
`a_drag_stops_at_the_oldest_history_not_at_what_was_read`, and the range one,
which now also pins the window a moment *before* the list has.

A third reading, after those six were fixed - and the same lesson: the faults
were in what the *previous* fix had left true only by accident.

**The event read after a drag asked for the stretch the picture was still at.**
`read_events` takes `window_of`, which is the cursor less half a width - and at
that moment the cursor is the *picture's* moment, because the finger's has just
been taken out of `scrub`. A drag of a full width therefore read the events of
the stretch it had left, and the strip it landed on showed no marks. It reads
`at ± zoom/2` now, and `at` is held to the recording once more first: a read may
have answered while the finger was down and said where the beginning is.

**And a clamp could panic.** `clamp_to` puts the two bounds in order before
`i64::clamp`, which panics when they cross. They cannot cross while a list only
grows, but the panic would happen inside a frame, which is a crash rather than a
wrong line on a strip.

One thing outside the strip came out of the same reading: the events URL had a
run of thirteen spaces in it, left by a wrapped line. The URL parser
percent-encodes them and the box parses `before=123   ` as a number, so it
worked - which is why nobody had noticed.

## 61. The calendar becomes a place to go

*Landed 2026-11-03, in 2.1.53.*

The date button used to be a mode. Showing the calendar kept the width, but
leaving it set the strip to a day wide, and picking a date went to that day's
**first moment** at that width - so the calendar was a different timeline rather
than a look at the dates, and a viewer who only wanted to see which night it was
lost the hour, the minute and the width they had.

**Showing it now changes nothing at all.** The width is the one it was, the
events are the ones they were, the recording has been playing the whole time.
Leaving is therefore the same non-change, which is what makes the button a look
rather than a move - and a pick still being read is dropped with it, because the
button that showed the calendar is the one that leaves it.

**The date the picture is on is the way out.** A press on it asks the box
nothing and moves nothing: it returns to the strip exactly as it was left.

**Any other date keeps the time of day**, which is the part worth writing down.
`day_target` is `picked.start + (now - here)`, where `here` is the start of the
day the picture is in. That is a time of day and not an offset from a midnight
that was never found, because every day's start comes from the same walk through
the local clock - an hour at a time from *now*, so the walk lands on the same
second of the hour every day, and the two errors cancel. A day that is 23 or 25
hours long moves the walk and not the arithmetic.

**The moment may not exist.** A camera that records on motion has holes, and
"half past two yesterday" may be one of them; `nearest` takes the seek to the
closest recorded moment, which is the rule a scrub landing in a hole already
follows. A day with nothing recorded at all stays on the calendar and says so,
rather than returning to a strip that would look like a press that missed.

**And the width is not touched.** A date is a place, not a width: the strip that
comes back is the strip that left, and the moment it goes to is centred in it.

**The row is a row of buttons now**, not a band with marks: 38 points deep in the
52-point row, three apart, filled where the camera recorded and `TRACK` where it
did not, with the day the picture is on ringed in `FOCUS`. That ring is not
decoration - a calendar with no mark for "where you are" cannot answer "which
date am I on", and the same-date press depends on the answer being visible. The
name sits inside the button rather than under it, which is what makes it read as
something to press.

**And a row that does not fit slides.** Twenty-one days at the plan's 44 points
each is 924 points, and a phone's row is 360: eight days, and the other thirteen
were not there at all. The days are laid out end to end now and the row is a
window on them - `days_scroll` in points, clamped so it cannot go past either
end, and the painter clipped to the row so a half-visible button is cut by its
edge rather than drawn over what is beside it.

Three things had to be decided with it:

* **A press that moves is a slide, and one that does not is a pick.** The two
  cannot be told apart until the finger lifts, so a press alone picks nothing and
  the day is taken on release - with a slop of four points, which is a touch
  screen's own.
* **A finger that leaves the row keeps sliding it.** The row is a window on the
  days and the finger is still pointing at a place in them; stopping at the edge
  would make the last day reachable only by aiming at the very edge.
* **The arrows slide it a day a press.** A remote has no finger, and a day it
  cannot reach is a day that is not there. A day a press rather than a day a
  frame, because twenty-one days is twenty-one presses and not a flood.

**And it opens on the day the picture is on.** A calendar slid away from that day
cannot answer "which date am I on", and the ring is the answer - so showing it
brings that day into the middle, once, and then leaves the row wherever the
viewer puts it. `days_follow` is the flag; it waits for the list if the days have
not arrived yet.

**A day that gains an hour put the pick an hour early.** Found on the box on
11/03: picking 11/01 landed at 13:30 for a 14:30 moment, and every other date was
right. The distance into the day was added as *seconds*, and 11/01 is twenty-five
hours long - its clock goes back at two in the morning - so the same distance
lands an hour early; picking *from* that date lands an hour late, which is the
same fault seen the other way and was not noticed because nobody had tried it.

`same_clock` reads the clock at the answer now and takes the difference out, once:
an hour is all a day can be out by, because twenty-one days hold at most one
transition, and a moment a clock skipped altogether has no moment of its own to be
taken to - the correction puts it an hour before the gap, which is the nearest
thing that exists. A platform with no clock falls back to the distance in seconds,
which is what a day that is a day long wants anyway.

The test walks a twenty-five-hour day: 14:30 on 10/31 is 15:30 past 11/01's start
and reads 14:30 there, and carrying that back to 11/02 takes the hour off again.

**And it is as long as the recording, not three weeks.** `DAYS` was twenty-one,
and the box's answer only decided which of those twenty-one were dark: a camera
with ninety days of recordings could not be taken to the ninetieth, and one that
had been off for a week had a week of buttons that led nowhere. The walk now goes
back until it passes the **earliest** day the box named, and only the days it
named are kept - so the row is as long as the recording is, and a day with
nothing on it is not a button at all.

Two things follow from walking backwards. The first is that a day's start is the
*last* sample the walk sees of it rather than the first, so `current.start` is
rewritten on every sample of the same day: what is kept is the oldest moment the
clock was seen at, which is what "the first moment of the day" was always meant
to be. The second is that the walk needs a bound - `CALENDAR_LIMIT`, three years
in hours - or a camera whose clock is wrong by a decade would walk to the
beginning of time inside a frame.

## 62. The strip's keys were read by nobody

*Landed 2026-11-03, in 2.1.55.*

§58 said a remote could work the strip: Down from the controls puts the focus on
it, left and right walk it, Up leaves. The code for all of that was there. **None
of it ran.** The bar's controls are members of the navigation layer, and
`parse_keys` took all four arrows out of the queue whenever one of them had the
focus - so by the time the strip was drawn and asked whether Down had been
pressed, the answer was always no. A key that is consumed is a key nobody below
can see.

**Up and Down are left in the queue when the focus is the bar's own.** Its scope
is a row with nothing above or below it, so the layer has nowhere to put them
anyway; the strip underneath is what they lead to. Down takes the focus into it,
Up hands it back to the first control - the handset, during a call, which is the
only control there is.

**The page keys are the events while the strip has the focus**, and the wall's
pages everywhere else. That needed two other places taught: `keys_of_the_wall`
turned the page from wherever the focus was, and `keys_of_the_application` took
the bar down on a page key - which would have taken the strip with it, one frame
into a jump.

**And a held arrow stepped once a frame.** Sixty steps a second, and sixteen times
the distance after a second and a half: the acceleration was written as a
multiplier on a step that was already happening every frame. `hold_step` is the
clock it was missing - a step at once, then one every 160 ms; twice the distance
every 120 ms after half a second, four times every 100 ms after one and a half.
A press is still one step, which is what a tap of the remote is.

Not watched on screen: a keyboard is not a finger, and what the arrows do is
arithmetic on the same `move_to` a drag uses.

**And egui walks the focus on the arrows itself.** 0.32 reads an arrow as a
*direction*: `Focus::begin_pass` notes it, and `end_pass` gives the focus to the
nearest widget that way - unless the focused widget's `EventFilter` claims the
arrow. The bar's controls are covered, because `Nav::finish` sets that filter on
whatever the layer has focused. **The strip is not on the layer**, so its filter
was the default and the first arrow press moved the focus off it: one press and
the strip was gone. It locks both axes now, and so does the bar's seat, which is
not on the layer either.

**And a focus that is not the bar's own went back to the seat every frame.** The
end of the frame has a second rule about the focus: anything the bar does not
recognise is put on its seat, so the arrows have somewhere to stand and the
panels behind it cannot take them back. The strip is neither a bar control nor on
the navigation layer, so **both** rules took it: entered on Down and handed to the
seat in the same frame. The seat draws nothing, so the ring on the button simply
went - and the next arrow walked off the seat onto the first control, which is
"left or right brings the focus back to the button". That was the one actually
being seen, and the other three were in the way of fixing it.

So there were **four** faults, and any one of them was enough to make the strip
unreachable: a Down taken out of the queue before the strip could see it, a focus
the first Left took away, a focus surrendered at the end of the frame it was given
in, and a focus put back on the seat. The first two were found by reading; the
last two only by writing the frame down - `the_strip_keeps_the_focus_after_it_is_entered`
runs the sequence both ways, and the run that models the old rules ends
`button, seat, nothing, seat, button, button`: the ring gone, the arrows walking
the seat back onto the button, and no timeline anywhere in it.

`egui_walks_the_focus_on_an_arrow_unless_the_widget_claims_it` pins the other
half - without the lock the focus lands on the widget below, with it the focus
stays - so an egui that changes its mind about arrows is a failing test rather
than a strip that quietly stops working.

**What it cost, and what to do next time.** Four faults and four rebuilds, and
three of the four were in the same place: the end of a frame, where a focus is
surrendered if the navigation layer does not own it, put back on the bar's seat if
the bar does not recognise it, and given a lock filter by `Nav::finish` if it is
one of the layer's own. Each rule reads as sensible on its own and none mentions
the other two. **A widget that is not on the navigation layer cannot keep a focus
in this application without being exempted from all of them.**

The way to find that is not to read harder. Three readings of the same code found
three faults and each fix was followed by "still not working", because the fourth
rule was in a function nobody had a reason to open. What found it was **writing
the frame down**: a headless `egui::Context` in a test, a button above and the
strip below, the keys pressed on the frames a viewer would press them, and the
application's end-of-frame rules modelled in the order they run. That test failed
in exactly the shape the viewer described - `button, seat, nothing, seat, button,
button` - and the fourth rule was visible in the diff between what the model did
and what the code said.

So: **when a focus will not stick, test the frame, not the code.** A focus is not
a property of a widget; it is what three or four rules spread across the frame
agree on by the time the frame ends.

## 63. The ring the platform draws, and the bars a key asked for

*Landed 2026-11-03, in 2.1.55.*

Two faults found on the screen once the strip finally answered the arrows.

**The focus ring was not the buttons'.** The strip's ring was written as `FOCUS`
at `FOCUS_WIDTH`, which is what the bar's buttons get - on a phone. On a desktop
it was egui's own ring: `theme::install` fills the style of the theme *in force*,
and with the preference left to the system that is the light slot on a light
machine, whose `widgets.active` is egui's. So the ring is **taken from the style**
now - `ui.style().visuals.widgets.active.bg_stroke`, the very value the buttons are
given - and the preference is pinned to `Dark`, so the style in force is always
the one the application filled. A phone has no system theme to disagree with,
which is why the two agreed there.

**And Up out of the strip woke the bars.** `viewer_active` reads "the focus is not
on the wall" as "the viewer is in the menus" and asks for the bars on any key at
all. The strip is neither the wall's nor the bar's, so Up - which hands the focus
to a control - was read as a request for the menus, and the bars came up over a
full-screen picture. The rule that already exempts the bar's own controls exempts
the strip now: it is the picture's own surface, and using it is the viewer at the
picture.

**A press no longer takes the keys.** `timeline_input` asked for the focus on the
press as well as on Down, so a finger or a mouse on the strip left the ring on it:
the remote's mark, drawn by a thumb. Nothing in the pointer path needs the keys -
a drag is tracked by `scrubbing` and a tap by `scrub`, both of which are the
application's own - so the line is gone, and the ring comes from Down and nowhere
else. A strip that already had it keeps it, which is what "the ring is the
remote's" means when the remote is already there.

**And Escape woke the bars where Back did not.** `viewer_active` read `owner`,
which is stored at the end of the last frame - and egui takes Escape as "drop the
focus" at the beginning of the next one. So the very press that left the menus was
answered with a value that still said "in the menus", and the bars came up behind
a bar that was closing. Back is not touched by egui, which is why the two keys
behaved differently for the same press. It reads this frame's focus now.

Both are old: the first since the strip took the pointer at all, the second since
`owner` was stored rather than read.

**And a press on the wall woke the bars.** `viewer_active` reads "the focus is
not on the wall" as "the viewer is in the menus", and answers *any* input with
"yes, keep them up". A press on the wall is the wall's - `actions.focus` takes the
focus back from whatever control held it - but it was answered as a menu press
first, so the bars came up **before the wall was drawn**. The bars take their
height from the wall: the tile under the pointer was no longer where the press was
answered, so the click landed on another tile or on none at all.

That is why the picture could be magnified once after a start and never again
after coming back from it. The first time there is no focus anywhere, so the rule
never fires and the double click lands. After a viewport has been left, something
still holds the focus - the seat, a control, the strip - and the first press of
the next double click is spent resizing the wall instead of placing the ring; the
second press then has nothing to be a second press on.

`menus_input` is that rule with the pointer told apart: a key, or a press in the
band a bar occupies, is the menus - a press anywhere else is the wall's, and the
wall takes the focus back rather than the bars taking the press. The single click
that places the ring and the double press that magnifies are the same gesture
again.

**And the bands were in the wrong place.** `Chrome::bars` keeps the rectangles
the two bars were last drawn in, because the band a bar occupies is the pointer's
way of asking for it back while the bars are away. `in_a_bar_band` read their
**absolute** y, though, and the doc above it had always said only their *height*
was meant to be read. A start in full screen draws the bars once in the window
the window still is - 1280 x 720, say - and the screen is 1920 x 1080 by the time
anyone clicks: the bottom band's 690..720 is the **middle** of that screen.

Two things followed from that one rectangle, and both were the report. The
overlay that claims the band for the pointer (see `bands_hidden` in
`draw_chrome`) sat over the middle of the wall and ate the press, so no ring moved
and no double press began; and `viewer_active` read the same press as a request
for the bars, so the bars came up over the picture. Summoning the bars re-measured
them at the real size, which is why the double press worked again from then on,
and why a windowed run never had the fault at all.

`bands` holds the rectangles to the screen the viewer is looking at, and both the
overlay and the band test go through it. `a_band_from_another_screen_is_not_a_band_in_this_one`
pins it: the bands of a 720-tall window asked about a 1080-tall screen are at the
top and bottom of *that* screen, and a press in the middle is the wall's.

**How it got here.** Two pieces, three days apart in October, and neither is wrong
on its own. `v1.1.60` (2026-10-05, *adjust full screen navigation*) gave the band
an overlay that claims a press in it for the pointer, and a test that reads the
stored rectangles' absolute y. `v1.2.101` (2026-10-08, *Start the viewer full
screen in one step on every desktop*) made the window full screen from the
viewport builder, with the bars taken away at once - so the one frame the bars are
ever measured in can be the window the window still is. A band is a band and a bar
is thirty-six points tall; it is the two together, in a state nobody calls normal -
full screen, bars hidden, a window that was resized before the bars were ever
drawn - that puts the band in the middle of the picture.

The code is identical in 2.1.53 (`git show 44e6113` has the same overlay and the
same absolute-y test), so nothing was *introduced* between 2.1.53 and this build:
what differs is the state, and the state is the size the bars were last drawn at.
The fix takes that dependence away rather than the symptom: only the heights are
kept, so no resize can put a band anywhere but the top and bottom of the screen.

## 64. The bar's row changes under the focus

*Landed 2026-11-03, in 2.1.56.*

Three small things, all of them about a focus that is a **place in a row** rather
than a control.

**A row that is not the row it was.** Entering a recording replaces the camera's
controls with the recording's - twelve of them, in another order - and leaving it
puts the camera's back. The focus is `control(index)`, and the index means
something else in the new row: the ring came back on a control nobody had chosen,
and which one depended on where in the old row the viewer had been. Both ways
across now put the focus on the **seat**, which draws nothing and takes the first
arrow onto the first control: the viewer has not chosen anything in this row yet.
That is the same place the bar opens on, so there is one rule rather than two.

**The strip hands the keys back where it took them.** Down remembers the place in
the row it came from (`from_control`) and Up returns there, instead of always to
the first control - a viewer who walked to the sixth button to get here does not
want to walk back from the head of the row. From the seat there is nothing to
remember, and the first control is what the first arrow would have chosen anyway.

**And the calendar is a row of buttons, so it gets a cursor.** It had sliding and
picking with a finger, and the arrows only slid the row: nothing said *which* day
a press would take, and there was no way to pick one without a pointer. The ring
is now the cursor's - the day the remote is on, moved a day a press, with the row
sliding to keep it in view - and the confirm key picks it. The day the picture is
on is still marked, by a brighter button rather than the ring: with the ring on
the cursor the two questions are different ones, "where would a press go" and
"where am I already".

Two tests hold the arithmetic: `a_control_is_known_by_its_place` and
`the_calendar_follows_its_ring`.

## 65. A rate that goes to eight, and controls with nothing beyond them

*Landed 2026-11-03, in 2.1.57.*

**The speed ladder gains an eight.** One, two, four, eight, one. The session
divides the wall clock by the rate, so the picture advances eight seconds per
second; the sound stays out of anything but one, as it always has. The ladder and
the word the control carries are `next_speed` and `speed_label` now, and a test
walks the one through the other: the number the viewer reads has to be the one the
next press leaves behind, and two lists that are written separately are two lists
that drift.

**And two controls are grey when there is nothing beyond them.** Only the two that
widen the strip: at either end of the ladder `step_zoom` has no next step, and the
control is drawn grey and takes no press.

The other four were tried and taken back out, one pair at a time. **The event
jumps**: a strip holds the events of the stretch it shows, and a press with nothing
in that list reads a day of them before it says there is none - greyed on the list
the control would be grey over an event it could reach, and greyed on the end of
the recording it stays grey for the whole minute of nothing before it, which is the
case a viewer notices. **The two steps**: a step off the end of a recording takes
the picture to the end, which is what the press asked for, so there is nothing to
grey - the control does what it says even at the edge.

A control that is right most of the time is worse than one that never claims to
know, and only the ladder's ends are a fact this side can read before the press.

`tilebar::draw` takes a `muted` slice beside the controls. A muted one is drawn in
`TEXT_DIM` and takes no press (`Sense::hover`), and it **keeps its place in the
row and in the walk**: a bar whose controls moved about as a recording played
would be a bar nobody could aim at, and a walk that skipped them would leave the
focus with nothing to own it.

**And the names turn with the picture.** A calendar on a picture drawn turned runs
down the screen, and its days are buttons as wide as the row is deep - a name
written across one was the last thing on that side of the wall that did not turn,
while the times above the strip already did. The names are `turned_text` now, like
everything else on a turned row.

**And the focus goes on past a greyed control.** A greyed control is drawn, takes
no press, and is no longer in the walk - so a focus left on one has nowhere to go.
Pressing "more detail" at the end of the ladder greyed the button the ring was on:
the ring went, and the row could not be walked past it, because the walk stopped on
a control that could not take the focus and the arrows had nothing to step from.

Two halves to it. `tilebar::draw` leaves a greyed control out of the navigation
layer, so the walk steps over it; and the end of the frame hands a focus that is on
one to the **next live control** (`tilebar::next_live`), round the end of the row -
to the seat only when the whole row is grey. Round the end rather than to the seat,
because a viewer who walked to the far end of the bar expects the row to go on. A
stop the walk cannot leave is worse than a control nobody can reach.

**And the read was the drag's, not the movement's.** `read_older` was asked for by
the drag itself, and by a read that had just landed - so a finger filled the strip's
left edge and a held arrow did not: the cursor walked off the end of what had been
read and left a band of nothing there, until a drag or a change of width happened
to fill it. Every way of moving the cursor passes through `move_to` - an arrow, a
step, an event jump, a drag let go of - so that is where the read is asked for now,
and the strip is as long as the recording however it was walked. The obligation is
the same one either way: the strip is drawn a whole width around the cursor, so the
list has to reach half a width behind it.

## 66. The corner says what kind of picture it is

*Landed 2026-11-04, in 2.1.61.*

Three corners of a tile are about the stream: whether it is moving, what moment the
picture is of, and what it is being pulled over. A recording is not a stream, and
each of the three had an answer that was true of the camera and false of what was
on screen.

**The stream corner** was a dot coloured by `ConnectionState`, and the word was the
stream it was pulled as - `Main`, `Sub`. A recording has no state to report and no
stream to name: it is one file, written down once. It is drawn as what it is now, a
**triangle** in the accent colour and the word `Playback` (`osd-playback`), which is
the mark every player uses for the same thing. `OsdLine.dot: Option<Color32>` became
`mark: Option<OsdMark>` - a dot or a triangle - because the mark is a **question**
now, not just a colour, and a triangle on a picture drawn sideways is turned with
the line it leads (`draw_mark` takes the angle the text is drawn at).

**The moment** was already the frame's own - `Tile::clock` is `frame.at`, which only
a recording sets - but a seek replaces the channel and the first frame of the new one
is a request away, and in that gap the corner fell back to `local_now()`. A
recording saying "now" is the one thing it never means. `playback_clock` answers with
the frame's moment when there is one and the **cursor's** until then, so a seek reads
as the moment being fetched rather than as the moment it is being fetched at.

**The transport corner** named the camera's connection mode and its rtsp or MSE url.
A recording is not pulled from the camera: it is pulled from the server that holds
it, over the web, from `…/api/<camera>`. `FrigateOrigin` names that address now
(`api_base`), and the session that fetches the segments builds its requests from the
same function - one path, built once. The transport word is the scheme the server
answers on, `HTTP` or `HTTPS`, because the port a viewer logged in against is not the
open one and reading `HTTP` over it would be a small lie about what they are trusting.
The scheme is not repeated in the address beside it; the room a corner has goes to
the part that names the server.

What was **not** changed: the name, the codec, the frame rate and the format. Those
are the picture's own and the recording's channel reports them, so they were already
right - and a corner that reports the recording's codec is more use than one that
reports the camera's.

**The mark, a second time.** Three things were wrong with it on the screen, and one
of them was not about the mark at all.

*The triangle was too big.* It was drawn 30% larger than the dot "because a triangle
covers less of its circle" - true of the area, wrong about the impression: the eye
compares heights, and a mark 30% taller reads as a mark of another size. All three
are the dot's diameter tall now, and what they fill of that box is the shape's own
business.

*It did not pause.* A recording held still was still drawn as a triangle, so the
corner said "playing" for a picture that was not moving. It draws the bars now -
`OsdMark::Pause` - and the word stays `Playback`: the picture is still a recording,
and only what it is doing has changed. The corner answers the same question a
player's own button does.

*And it sat low beside the text.* The mark was placed at the middle of the **line
box**, and the ink is not in the middle of the box. Measured on Windows at 20pt
monospace: the box is 23.41 tall, its middle 11.7, while `Playback` puts its ink at
0..19 - centre 9.5 - and `回放` at 2..22 - centre 12.0. So the mark was 2.2pt too low
beside English and 0.3pt too high beside Chinese, and the same code could not be
right for both. Every glyph carries the rectangle its ink is drawn in (`uv_rect`), so
`ink_centre` is the union of those rectangles and the mark is centred on it. Spaces
have no ink and are skipped; a line with nothing drawn falls back to the box.

**The reason the corners looked misaligned was the font, not the drawing.** Laid out
side by side, `1920x1080 填充` had its hanzi a quarter of the type size below its
digits. Both are on the same baseline in epaint - `pos.y = font_impl_ascent` - so a
difference there is a difference between two **faces**: the monospace face a machine
has (Consolas: ascent 0.74em, and a deep descent to match) and the CJK face it falls
back to (Microsoft YaHei: ascent 1.06em). At 20pt the baselines were 14.84 and 19.66.
The proportional family was already aligned - Segoe UI and YaHei are 21.59 and 21.16 -
which is why only the tiles' numbers ever looked wrong.

The fix is a `FontTweak` on the monospace face: `baseline_offset_factor` moves a
face's baseline without changing the row it defines. The value is **measured at
install**, not written down: a scratch `egui::Context` is given the same definitions,
`M` and `回` are laid out at 100pt, and the distance between their baselines is the
answer, as a fraction of the size. Measured because the faces are the machine's -
Consolas against YaHei here, Roboto Mono against Noto on Android - and because a
number chosen on one platform is a wrong number on the next. A machine with no CJK
face lays the character out in the monospace face itself, the gap is zero, and
nothing is tweaked.

Only the monospace family is touched, and the monospace family is only the OSD's own
text (see `FontId::monospace` in the crate), so the interface is not moved. The
side effect is the one that was wanted: the ink of a monospaced line now sits in the
middle of its row instead of hanging from the top of it.

`the_monospace_latin_sits_on_the_cjk_baseline` and
`the_mark_sits_on_the_ink_and_not_in_the_middle_of_the_box` hold both halves.

**The end of a range, and the rate beside the word.** Two more things the corner
was saying that were not so.

*A recording that ran out was drawn as playing.* It stops on its last frame and the
session ends - `ConnectionState::Finished` - and the corner went on drawing the
triangle, because `paused` only ever meant the viewer's own hold. The corner's
question is whether the picture is moving, so `still(paused, state)` answers it for
both: held, or out of range. Which of the two it is, the timeline says - the cursor
is at the end of the range for one of them and wherever it was left for the other -
and the corner has no room for the difference.

That left the bar's play control saying "press to pause" over a picture that had
already stopped, and pressing it did nothing: the session it would have held is gone.
So the control draws **play** when the picture is still (`playback_still`, the same
`still` the corner uses - one rule, so the two cannot disagree), and the press starts
the recording again from `playback.opened`. That press is the seek a step back makes:
the session that reached the end is gone, so the seek is another range, and
`start_seek` puts the rate the viewer chose back on the new one.

**Starting again rather than carrying on** is the choice that press makes. A range
that ends before the recording does has more after it, and going on would be right
there - but the corner cannot tell the two apart: `Finished` is the end of the range,
and the range ends at the newest moment the box has just as often as it ends in the
middle of the night. Carrying on would then have to be decided by comparing the
cursor with the newest segment, which is a guess a few seconds wide, and a play that
sometimes runs forward and sometimes replays is a play nobody can predict. Going on
is what the forward step, the event jump and the drag are for; play at the end means
play it again.

*And the rate is written beside the word.* `Playback 8×` - only above `1×`, because
the corner next door is the frame rate, and the frame rate is measured on the wall
clock: at eight times it reads eight times the recording's own, and `Playback 8×` is
what makes that number make sense. At `1×` there is nothing to explain and the corner
keeps its width.

**A rate is a measurement, and there is none yet.** Opening a recording showed
`0.00fps` and `0kbps` for several seconds, which reads as a stream that has stopped
and is really a stream nobody has measured. Two things make it: the sample published
with the init segment names the codec and the size before any picture exists and
carries a rate of zero by construction, and a window that closes before a frame has
been counted measures nothing. Add the login, the playlist and the first fragment -
all read before the first picture - and the zeros last as long as it takes to get
going.

The corner prints `—kbps` and `—fps` until the channel has counted a frame
(`total_frames > 0`, which `apply_stats` already treats as "this stream delivered
data"), the way the codec is a dash until the stream has described itself. A zero
that was measured still prints as a zero: a recording held still keeps the last rate
it had, and one paused before its first sample shows the dash until it is let go.

**Live looks faster, and it is not the measurement that differs.** The window and
the init sample are the same in every session - a live one publishes a rate of zero
with its negotiation too. What differs is *when the channel started*: a camera's
channel has been running since the page it belongs to was opened, so its numbers are
already in the store by the time anyone looks at the tile, and magnifying it changes
nothing about the channel. A recording's channel is created by the press, so its
first window starts then - and its startup is the long one: a login, a playlist and a
fragment the box has to cut. Watch a live channel that has just connected and the
same zeros (now dashes) appear for the same two seconds.

## 67. The clock a rate moved under

*Landed 2026-11-04, in 2.1.62.*

Eight times, then back to one, and the picture stops. It is not the reader and not
the decoder: the session is asleep, and it is sleeping on purpose.

A recording is played against a clock. A sample's due moment is `began + played`,
and `played` is its distance into the picture divided by the rate - so **the rate
divides the whole stretch already shown, not the step about to be shown**. That is
correct while the rate holds: eight seconds into the picture at eight times is one
second of wall clock. It stops being correct the moment the rate changes. Eight to
one turns those eight seconds into eight seconds of wall clock, so the due moment
jumps seven seconds into the future for every second already played, and the loop
does what it is told: `sleep(due - now)`, capped at `LONGEST_WAIT` - two seconds.
One picture every two seconds, until the wall clock has caught up with a moment
that is seven times the length of everything already watched. That is the freeze.

Slowing down was the direction that broke. Speeding up moves the due moment into
the past, and the `MAX_LAG` branch already re-anchors a clock that is behind - so
one to eight always worked, and eight to one never did.

`due_at` is the clock now, and it re-anchors when the rate differs from the one it
was anchored at (`clocked_rate`): `began = now - played`, which puts the sample
about to be shown due **now**, and leaves the ones after it spaced by the new rate.
A change of rate means "from here on, at this rate", which is not something a
division can say - the division has to be given a new origin.

`a_rate_that_slows_down_is_anchored_where_the_picture_is` pins it: eight seconds in,
one second of wall clock so far, the rate going to one - the sample is due now, and
the clock is set back to the picture rather than left seven seconds ahead.

**And the rate was dropped on the floor.** A seek that replaces the session - one made
after a recording ran out of range, or anywhere outside the playlist the open session
holds - asked for eight times and got one, while the control still said eight.

The control is a set of `watch` channels, and every setter wrote with
`Sender::send`. **`send` fails when there is no receiver** - it does not store the
value and returns an error, which every setter threw away with `let _ =`. A control
is made by the command that starts a session (`Endpoint::vod`), and the session
subscribes to it when its task first runs: between those two moments there is no
receiver at all. `start_seek` calls `play_recording` and then `set_rate`, both in
that window, so the rate was written to a channel nobody was holding and lost. The
new session then subscribed and read the default `1.0`.

`send_replace` stores the value whether anybody is listening or not, and all four
setters use it now. The same hole was in the **hold** and the **jump**: a press or a
step asked for in that window was dropped the same way, which is why a seek could
come back unheld or a jump could do nothing at all - the "sometimes" in reports about
both.

`a_control_keeps_what_it_is_told_before_a_session_listens` is the failing case: set a
rate on a fresh control, subscribe afterwards, and it reads what was set. With `send`
it reads `1.0`.

## 68. The days a box counts in

*Landed 2026-11-04, in 2.1.63.*

The calendar started at the 1st and the camera had recordings from the 31st. The
list was not dropped on the way in: the box does not call that day the 31st.

`/api/recordings/summary` answers in **UTC** unless it is given a `timezone`, and
the code sent none - on the reasoning, written in the doc comment, that the box
would answer in its own. It does not. Asked bare, this box answers `2026-11-01`
onwards; asked for `America/Los_Angeles` it answers `2026-10-31` onwards, and the
two lists are the same recordings. The recording that starts at 17:00 on the 31st
is 01:00 on the 1st to a box counting in UTC, and a day the calendar never saw is
a day with no button.

The calendar draws its days in the **viewer's** clock - `local_at`, the same clock
the strip's times are written in - so that is the zone the box has to be asked in.
This program has no IANA name for its own zone: the platform APIs hand out an
offset, or a Windows zone name. What it does have is the offset, and tzdata has a
name for every whole-hour offset - `Etc/GMT-8` is eight hours **ahead** of UTC,
the sign inverted, which is a tzdata convention and the one place that inversion
is written. `blackout::zone_name` builds it from the local clock and the epoch,
with the days-from-civil arithmetic written out for the one subtraction it needs.

Two edges, both documented in the code: a zone half an hour off (India, parts of
Australia) names the hour it is nearest, so its day boundary moves half an hour
and only a recording within half an hour of midnight can land on the wrong day;
and a fixed offset does not follow daylight saving, so a recording within an hour
of midnight on the day the clocks change can do the same. Both are an hour's worth
of edge on a calendar, against a day that was missing entirely.

The `+` is escaped: a query string reads it as a space, and every zone west of
Greenwich has one - `Etc/GMT+8` sent as it is arrives as `Etc/GMT 8`, which the
box answers with UTC, the very answer the parameter exists to avoid.

## 69. A hole is not an ending

*Landed 2026-11-04, in 2.1.64.*

Two reports, one cause. Playing into a gap stopped the picture and stayed stopped,
and pressing play from there jumped to today's recording.

**The box ends the playlist at the hole.** Asked for a range that spans a
three-hour gap, this box answers with the fragments *before* it and then
`#EXT-X-ENDLIST` - nothing of what is past it. So a session that reports `Finished`
is saying "there is nothing at this moment", and the app was reading it as "the
recording is over": the picture froze at the edge of a stretch, which is the first
report.

What comes next is the beginning of the next stretch, and the app already had the
machinery for it - `stretches` closes the seams between segments and starts a new
stretch at every hole, and `window_at` never builds a range across one. So
`recording_stopped` carries the picture on: at the next stretch when the list held
for the strip already reaches it, and otherwise after a read of the segment list
past the hole, a day wide, which is the length a night-long gap needs. A look in
flight is not repeated; a read that fails is forgotten rather than read as "nothing
after the hole"; and nothing is done while a finger is on the timeline, because a
continue would take the picture somewhere else under the hand.

**And the press was aimed at the wrong place.** The rule from the last round -
"play at a stop starts again from `opened`" - took `opened` to mean "where the
viewer was watching". It is where the *session* opened, and a viewer who opened at
today and scrubbed back to the 31st is carried back to today by it: the second
report, exactly. The press means "keep going" now, the same as the automatic
continue, and only a look that found nothing - a recording with nothing after the
hole - starts again. It starts from the beginning of the stretch the picture
stopped in, unless `opened` is inside that stretch too, in which case the session
is what "again" means and `opened` is the answer.

**And "the next stretch" was read off a list that is not a record.** The segment
list is what has been *read*, and reading happens where the viewer has been: a
session opened today and scrubbed back to the 31st leaves a list holding both and
nothing between them. Taking the first stretch after the stop from that list put
the picture at **today** - the second report, one round later: the 31st ends at
23:22, the next stretch in the list is this morning's, and the ten hours of the
1st that the list knows nothing about were never considered.

So the app remembers what it has **asked about**: `covered`, a merged list of the
ranges the box has answered for, empty answers included - "asked and there was
nothing" is exactly what a hole is. A stretch counts as the next one only when the
time between the stop and it is covered (`covered_between`); otherwise the answer
is a read, and the read's own range becomes covered. Asked about the 31st and
today and nothing else, the app now reads past the hole and finds the 1st at
09:28, which is where the recording actually resumes.

**A hole longer than a day** is looked past a day at a time. The first read covers
the day the picture stopped in; a day that holds nothing is answered in two bytes,
and the next day is asked about from where that answer stopped - so a camera that
was off for three weeks is twenty-odd small requests and then one that finds it,
rather than one enormous one. The chain stops at a month (`HOLE_LIMIT`), where the
recording is not "after a hole" any more but somewhere else in the archive, and the
calendar is what finds it. Each answer is recognised by the range it asked about,
because a chain of reads and the strip's own reads are in flight together.

`a_recording_carries_on_past_a_hole`, `a_sparse_list_does_not_say_what_comes_next`,
`what_has_been_asked_about_is_merged`, `a_hole_longer_than_a_day_is_looked_past_a_day_at_a_time`
and `a_look_is_recognised_by_its_range` hold the halves, and
`a_press_at_a_stop_starts_again_where_the_viewer_is` the last.

## 70. The strip's right half

*Landed 2026-11-04, in 2.1.65.*

Pick an earlier day, drag towards later moments, and the strip runs out at the
cursor: nothing to its right, and at the edge a tile that says the stream failed -
"nothing recorded at that moment".

**Nothing read forward.** The strip is drawn a whole width around the cursor, and
only half of that was ever asked for: `read_older` goes back, `read_around` reads
either side but only when a seek lands outside the list, and a session reads the
range it plays. So the right half of the strip was fed by whatever the last range
happened to reach, and a drag towards later moments walked off it. `newer_window`
is the mirror of `older_window` - half a strip ahead of the cursor, and never into
the future, where a recording has nothing - and it has a slot of its own
(`reading_newer`) so that a strip short on both sides at once does not starve one
of them. Asked where it is needed: on every move (`move_to`, which is where an
arrow, a step, an event jump and a drag all pass), while a finger is down, and
after every answer.

**A seek whose read was turned away waited for ever.** `read_around` returns early
when a read is already in flight, and nothing asked again when that read landed:
the seek's moment stayed in `to_seek`, and the picture stayed where it was with no
answer coming. The answer that lands now re-asks when the moment has still not
been asked about, and gives up - cursor back to the picture - when it has been
asked about and there is nothing at it. That is a hole, and the strip is how the
viewer leaves it.

**And a hole was reported as a failure.** `CoreError::empty` - "the box answered,
and there is nothing there" - was a permanent failure, so the tile drew the error
panel over a camera that was working perfectly and the toast said the stream had
failed. It is a `Finished` now: the picture stays, the corner says it is not
moving, and the continuation from §69 looks past the hole. A hole is not a broken
camera.

**And the window was measured against the wrong end of the list.** `newer_window`
asked "does the list reach the cursor's right" of the **newest segment in it** -
and a list holding the 4th as well as the 1st answers yes for ever: the newest is
days ahead of the cursor. So the right half of the 1st was never read, and the
strip ran out where the last backward read had stopped - 22:22 on the 1st, with the
recording continuous across it. The reach is the end of the stretch **at the
cursor** now, and the read is a strip ahead rather than half of one, so a drag is
one read per strip rather than one per movement. `a_later_day_does_not_fill_this_one`
is the failing case.

`the_strip_is_read_ahead_as_well_as_behind` holds the window; the rest is the
absence of a request that is no longer made.

**A review of the rest of the reading, after that.** Three more, all of the same
shape - a list standing in for what has been asked about.

*Inside the list is not the same as known.* `seek` read around a moment only when
it fell **outside** the list's span, and the span of a list holding the 31st and
today is four days it has never asked about: a seek into the middle of that
snapped to whichever stretch was nearest, which is a jump across days. It is
`covered_between` that answers now - an uncovered moment is read around first, and
comes back through `to_seek` like any other.

*And opening was not recorded as a read at all.* `PlaybackReady` carried the
segments but not the stretch they were asked about, so `covered` started empty and
the first drag after opening read the strip it was already holding - and waited for
the answer before moving the picture. The event carries the range now (`read`), and
that is what `covered` starts as.

*And a stop could be acted on for a moment the picture had not reached.* A session
that finished just as a seek was asked for reports `Finished` with the seek still
in flight; `centre_of` then answers with the *pending* moment, and the look past
the hole went looking past a hole where nobody had been. `recording_stopped` does
nothing while `pending` is set: what has stopped is the stretch being left, and the
seek's own session reports when it reaches a hole.

What the review left alone, having looked: the two read slots cannot starve each
other; `after_hole` is forgotten by a seek and by a failed read, and is sticky only
for the stop it was made for; `covered` merges empty answers, which is what makes a
hole a hole; a pinch widens the strip and both sides are read again; `pick_day`
reads its day through the same path. One edge is knowingly left: a read that
*fails* leaves `to_seek` waiting, so a seek made while the box is unreachable waits
until the next thing the viewer does.

**And a hold that nobody let go of.** The drag holds the picture while the finger is
down, and every way out of a seek lets go of it - except the ways out that *give up*.
Four of them, and each one left the picture held for ever: a moment that was asked
about and has nothing at it; a read that could not be made; a seek with no window to
play; and the session that replaced another, which started playing and so had to be
told about the pause the viewer had set. That is the "sometimes it freezes, and I
cannot make it happen twice": it takes a drag that ends somewhere the box has
nothing, which is not every drag.

The hold is let go of on all four now (`release_hold`, which respects a pause the
viewer set before the finger came down).

**And a stop could be ignored for a reason that was not true.** The guard added in
the last round - "a seek is in flight, so this stop is the stretch being left" -
tested `pending`, which is also set while a *playlist* is on its way and while a
moment asked for has not arrived. A session that reached a hole in either of those
windows was told to do nothing, and stayed stopped. The guard is `to_seek` now: only
a segment read on its way means the seek has not been answered. The pending moment
is dropped instead, because the session that would have taken the picture there is
the one that has just stopped.

**Two more passes, and three more of the same shape.**

*A wider strip was read on one side.* `set_zoom` - the bar's two buttons, a right
press, and a pinch all end there - read the list for the new width's **left** and
not its right, so widening the strip left its right half empty until something else
moved the cursor. Both halves are read now.

*And a seek into a hole stayed held.* The empty answer has its own path - "the box
was asked about this range and there is nothing in it" - and it cleared the wait
without letting go of the hold a press had taken, so the picture stayed stopped for
ever. It is the fifth of these: every way out of a seek has to release the
hold, including the ways that end in nothing. Gated on a seek having been the one
waiting, because a read of the strip's own comes back empty while a finger is still
on the timeline, and letting go there would start the picture under the hand.

*And the cursor was held to the edge of what had been read.* `clamp_centre` bounded
a drag by the newest segment in the list - which is what has been *read*, not what
was recorded. A drag into a hole, or past the last thing read, was pulled back to
that edge and could not be moved further: the strip stopped exactly where the
reading stopped. The bound is **now** instead - a recording has nothing in the
future - and the reads follow the cursor, so the list catches up. What the drag can
reach is what the camera could have recorded, not what this session has asked about.

### The live edge, and a hold that is not the viewer's pause

**A picture that stopped inside a file was leaping over the rest of it.** The box
serves a playlist only as far as it had fragments when the range was read, so the
last fragment of a range ends partway through the file the recorder is writing. The
stop was carried on at the *next* file's own start, which is nearer the live edge
than the box can serve: the playlist there ends where it begins, the session ends
where it began, and the stop asks for the same moment again - a playlist, a session
and a stop, one after another, for as long as the fragments are not cut. On screen
that is playback freezing for good, which is what it was reported as. It carries on
at the stop now (`carries_on`): the rest of that file is exactly what is being cut.

**A playlist that stops within two seconds of the moment holds nothing worth a
session** (`EDGE_PLAY`, `stops_short`). A moment is a whole second and a fragment is
not, so a playlist whose last fragment ends on the moment still holds the frame the
picture stopped on, and starting a session on it is that same stop again - the loop
above, one second longer. Two seconds is the least that is a picture rather than a
frame.

**`LIVE_LOOK` 5 → 2.** The wait is a poll, so it is a compromise between latency and
requests. A cut is worth about ten seconds, so at five a picture could stand still
for five seconds *after* the fragment it was waiting for had been cut - the viewer
sees a recording that has stopped, not one that is about to carry on. Two is under
the time it takes to notice.

**The wait is a hold the viewer did not ask for.** `hold_clip(index, true)` keeps
the picture from running on into a stretch the session cannot serve, but `paused`
stayed false and `still()` reads only `paused` and the channel state - so the corner
drew the *playing* mark over a picture that was not moving, and the bar offered
**pause** for a picture that was already stopped. `Playback::waiting()` is the third
thing `still` is told about now (`recording_mark`, `playback_still`), and
`toggle_play` reads it first: a press there is "ask again now", not "start over".
The last branch would have taken the picture back to where playback opened - a
minute, or another day - because a wait is not a range that ran out.

### The wait was a wait for a close

**A segment list is the wrong question at the live edge.** The box lists a file only
when it closes it, and serves the fragments of the file it is still writing. So
`look_live` - a segment read for the stop's own stretch - could not answer until the
recorder closed a file: ten seconds at the shortest, a minute on a box configured for
long files, with the fragments the picture needed already being served the whole
time. The wait asks the playlist now (`look_at_edge`), and its answer is a seek's
own: `start_seek` plays it when it reaches the stop and arms the wait again when it
does not. One request a poll, and the poll is bounded by the next cut rather than by
the next close. The range begins at the last listed file's start (`edge_from`),
because a range that begins anywhere else is cut - every fragment of it, 671-1034 ms
a time - and a stop is a fragment's end and rarely a segment's.

**A session started is a wait over.** `start_seek` clears `after_hole`: armed by a
probe and left armed by the session it started, the wait had the strip ask for the
same fragments again - a playlist, a session and a stop, one after another. Every
path that starts a session has to end the wait, the same way every way out of a seek
has to release the hold.

### A step past the segment list was a request storm

`segments_arrived` re-asked `read_around` for a `to_seek` the answer had not reached,
with no throttle at all - `read_around`'s only guard is `reading_older`, which that
same answer had just cleared. At the live edge the file the moment falls in is still
open, so every answer said the same thing: one two-hour segment list, about 150 KB,
57 ms apart - seventeen a second for as long as the file stayed open. An arrow press
at the edge was enough, and so was a drag to the right edge.

Two things close it. A moment the playlist already holds is a jump inside the running
session (`jump_inside`): no request, no decoder, and the segment list's end is not
the playlist's end - the file being written is served before it is listed. And a
moment past both is waited on rather than asked again, which is where the playlist
probe takes over.

### A look the box could not answer was forgotten

`after_hole = None` on a failed read left the picture stopped with nothing on its way
and nothing left to ask - the sixth of these, and the same shape as the others: a
slot cleared by an answer that was not an answer. `Looking` carries `at` now, and the
strip asks the same range again after `READ_RETRY`.

### The band stopped a file short of the picture

The band is drawn from the segment list, so at the live edge it ended at the last
closed file while the cursor sat on the picture - up to a file of empty track at the
cursor, which reads as "nothing recorded here" while it plays, and 17% of the strip
at the two-minute level. The last band reaches the picture now, and only while the
two are within `LIVE_EDGE`: a picture a day away from the last stretch is another
day, and a band drawn across the hole between them would be a lie.

### A wait that could not end

`after_stop` decided "the live edge" by comparing the stop with the clock, and the
clock alone cannot tell a recorder that is between fragments from one that stopped an
hour ago. A seek to "now" on a camera that is no longer recording is near the clock by
construction, so the wait armed - and asked for a playlist every couple of seconds for
as long as the picture was left there: a picture that never moved, and a bar that
offered **play** over it.

Both facts are needed now (`at_live_edge`): the stop is near the clock, and the newest
moment the box has listed is near it too. A camera that stopped leaves its newest file
behind, and the stop is then past the end of the recording rather than at the edge of
it - the conclusion a stop well behind the clock already got, reached by looking at the
box instead of the clock. A cursor dragged past everything goes back to the picture
(`to_seek` concludes rather than reading around), and a press there starts the
recording again rather than doing nothing.

### The cursor stops where the band ends

`clamp_centre` bounded the cursor by `now`, which is a moment the recording may not
have reached: at the live edge the band stops at the last file the box listed - or at
the end of the playlist being served - and `now` is a fragment past it. A drag could
therefore leave the cursor standing on empty track, which is the one thing a timeline
must not do: what the hand does and what the picture shows have to be the same.

The bound is the band's own right edge now (`recorded_to`), and the band is drawn from
that same answer, so the two cannot disagree. In the history the band reaches the strip's
own right edge - the reads keep it there - so the bound there is half a strip ahead of the
cursor, further than a drag or a held arrow reaches: nothing that could be pointed at
before is out of reach now.

### The edge is the recorded end, and that is the end of it

A drag to the band's edge landed on a moment the box had recorded but not yet cut, and
that drag was a wait: `stops_short` saw a playlist that stopped at the moment, and the
picture waited for the box to cut past it - a couple of seconds on a good day, eight in the
log. So the edge was moved to the *playable* end: the smaller of the listed file and one
second inside the served end, so that a drag there is a fragment jump inside the session -
one request, no decoder, 190 ms, and no wait at all. It worked, and it was a dead end.

**The playable end and the wait are the same thing.** A moment past the box's cut is either
waited on or not reachable, and taking it out of the band's reach only moves the wall: when
the picture reaches the end of its playlist - which is every time the recording is about to
carry on - the served end *is* where the picture is, so the band's edge was where the finger
went down and the cursor could not be dragged forward at all. Held to the picture as well
(`max(pictured, …)`), it was worse in the same way: a drag holds the picture, so a bound of
"at least the picture" is a bound of "where the finger went down".

So the edge is the newest moment *recorded* - the listed file, the served end and the
picture, within `LIVE_EDGE` of each other - and a drag to it may wait for the box. A wait a
viewer can point at is better than a stretch they cannot reach. What the band shows is what
has been written, which is what it says.

**And a step or a jump is not held to it at all.** `move_to` clamps to `now` (`clamp_move`):
the recording carrying on past a hole, an arrow, a jump to an event are decisions about
where the picture goes, and a moment the box has not cut yet is a wait, not a refusal. Held
to the band, the picture could not cross a hole - `next_stretch` carried it past one, the
moment was pulled back to where it had stopped, and a session restarted there every half
second. What a viewer sees is a strip that will not move and a picture that will not leave a
gap.

### An answer under a finger

`start_seek` cleared the drag's cursor and its `scrubbing` flag whenever a playlist
arrived - and a playlist can arrive at any time, because the live-edge wait probes every
couple of seconds and a probe armed before the finger came down answers after it. The
drag then lost its cursor: the strip jumped back to the frame the picture was on, and
the finger, still down, began a new drag from there. A flash and a jump back of a second
or two, and always where the wait is armed most often - the end of the recording.

A seek that lands under a finger is not the finger's, and is dropped now. The drag's own
seek is made when the finger is lifted, and that one numbers itself, so the answer it
waits for is the one it gets.

### A second of it was the range's end

Dragging to the very end of the band put the picture a second behind the finger: a jump
back, and then the picture going on from there. `begin_in` held the moment to the
*range's* end - `window.1 - 1` - and at the live edge the range ends exactly where the
band does, because `window_at` stops at the last file the box has listed. The playlist
serves the file being written before it is listed, so the moment was inside the playlist
all along and only the segment list said otherwise.

The moment is held to the playlist now, and a moment it does not reach is
`stops_short`'s business - a wait, not a session that starts early. The same drag through
the live-edge wait never showed it, because that window is `stop + LIVE_SPAN` and not the
segment list's end: which is why it only happened on some drags.

### A guess that was wrong: `nearest` and the tail

For a while the few seconds of that jump looked like `nearest` pulling a moment in the
band's tail back to the last stretch's end, and a fix for it was written. It was dead
code: `seek` asks `reach` first - "is this moment outside the segment list" - and a
moment in the tail always is, so it is taken there and `nearest` never sees it. `nearest`
is reached only for a moment inside the list, which is a hole or a stretch, and it does
the right thing with both.

Worth remembering as a shape: a clamp that never runs looks exactly like a clamp that
runs and is wrong, until the order of the checks is written down. The real cause was the
empty answer below.

### Forty reads a second under a finger

`read_older` and `read_newer` are called by the strip's own frame, which respects the
retry a short answer sets; a drag calls them once per cursor position and did not. At the
live edge that was the same ten seconds of segment list asked for on every frame - forty
reads a second at a box on the same desk, which is a box too busy to cut the fragment the
picture is waiting for. The retry is checked inside the two reads now, so every caller
gets it.

### An empty answer that was not the seek's

`segments_arrived`'s empty branch cleared `pending` for *any* read that came back with
nothing, and at the live edge the strip's own read comes back with nothing every couple
of seconds - the box has not cut the next file yet. So a seek waiting for its playlist had
its cursor taken away by an answer to a different question: the strip jumped back to the
picture (ten seconds, in the log: `centre=1794000079` against a `pending` of
`1794000089`) and forward again when the playlist it was actually waiting for arrived.

Only the seek's own read clears it now (`to_seek`). The strip's empty answer says the box
has nothing **new**, which is not the same as nothing **there** - and the cursor is the
one thing a viewer is watching while they wait.

### The marks went with a press that found nothing

`events_arrived` made the answer *the* list - one window, one list - which is right for a
read of the strip's own. But a jump reads a day *past* the strip, from the moment on
screen, and at the last event that day holds nothing: the press emptied the strip's marks
and left it bare until the next drag read them again.

A jump's answer is merged into the list now, and the strip's own read still replaces it.
The jump itself had to be told apart from the list for the same reason: it was gated on
`events` being non-empty, which after a merge is always true (the strip's own marks are in
it), so a press with nothing ahead would have jumped to the event it was already on, for
ever. What decides is the answer's own emptiness - `found` - and what decides merge from
replace is which read this was (`jump_ask`).

### What is left at the live edge, and why it is left

Four things are known and deliberately not changed. Each has a reason that cost more than
the symptom.

**A step can be swallowed.** `recording_stopped` clears `pending`, because the moment a
seek was waiting for is not coming. A *step* - an arrow, which takes no hold, so the old
session keeps playing - can have its playlist a request out when that session reaches its
end: the stop clears the pending moment, the continuation seeks from the picture's moment
and numbers itself, and the step's answer is dropped. Fixing it needs a "a playlist read
is on its way" flag, and a flag that outlives its answer stops the live-edge continuation
for good - which is worse than losing one arrow press.

**The last two seconds of the band cannot be played from.** `EDGE_PLAY` is two seconds:
the band stops two seconds before the end of what the box has served, because a moment at
the very end is a fragment with no picture after it - a session started there ends where it
began. Those two seconds are the price of the edge being a moment that plays at once, and
they are the same two seconds `stops_short` asks of a playlist. Lowering it to one gives
one more second of reach and makes the last session shorter; it is a knob, not a bug.

**A playlist that could not be read looks like a box without `/vod`.** `read_playlist`
answers `None` for both, and `start_seek` falls back to a `clip.mp4` for the range.
Telling them apart needs the error's shape carried through, and the fallback is not wrong -
it plays - only expensive: the box cuts the whole range for it.

**`starts_at` truncates, on purpose.** `start + sum as i64` can be a second short of the
playlist's real end while `fragment_at` walks f64, so the two disagree by up to a second.
Rounding would make the end overshoot, and `covered` would then claim a moment the playlist
does not hold - a session that ends where it began. Short is the safe direction: a moment
past the end is a new range, which is a request, not a stall.

### A step crosses a hole, a finger does not

An arrow walks the recording, and a hole is a stretch it does not have: the next
picture in the direction of the step is what a press asks for. `nearest` - which a drag
gets, and should - takes a moment in a hole to the closest recorded edge, and that edge is
the one the step came from. So a hole was a wall: between the last file of one day and the
first of the next, every press landed back where it started, and the arrows could not
walk over a night.

`across_hole` decides it for a step only, and takes the moment to the next file that way.
The first attempt asked `covered` first - "only a moment the box has been asked about" -
and that made the wall one-sided: a read marks what it asked for from where it began
*forwards*, so the second before the first file of the new day was never covered, and the
left arrow kept landing back on it while the right one crossed. The guard was the wrong
instrument: what it was protecting - a stretch nobody has read - is the moment past either
end of the list, and that is already left alone. A moment *between* two files the list
holds is a hole by the list's own account, and the list is the merged record of everything
the box has said.

A step back lands on a file's end rather than a second before it: `Segment::end` is a
moment the recording holds - `seek` counts it as recorded, and a range asked for around it
begins inside the same stretch - so `end - 1` would be a second of the recording given up
for nothing.

That last paragraph was wrong, and a step back onto the very end of a stretch is what
proved it. The list floors a file's start and ceils its end (`rounded` in
`discovery/frigate.rs`), so `end` can be up to a second past the last fragment the box
will serve. A seek to it is answered "nothing recorded at that moment" - which the
interface reads as a hole, not a refusal - and the picture never moves. `start` is floored
and so is safe to land on; `end - 1` is inside the file by construction and is what a step
back takes now.

### There were two arrows, and only one of them crossed

The first fix went in at `step_playback`, which is the bar's step buttons, and the report
that came back was that the keyboard arrows still could not cross. They are not the same
code: the strip's own keys are read in the strip's `ui` block - it is a slider for a
remote, so it takes Left and Right itself - and go to `walk_timeline`, which stepped the
cursor with a `move_to` of its own and had never heard of a hole. The step buttons and the
arrow keys now both land through `step_landing`, so there is one answer to "where does a
step go" rather than two.

What hid it: the forward direction crosses a hole even without any of this, because
`window_at` takes a moment in a hole to the beginning of the next stretch. So the right
arrow looked fixed - and the left one, whose `window_at` takes it *forward* to the same
stretch it started on, looked like a different bug in a different place.

### A refused seek is not the recording reaching its end

The box answering "nothing recorded at that moment" is reported as a *finish*, deliberately:
a hole must not be drawn as a broken camera. But `recording_stopped` read every finish as
"the picture reached the end of its stretch, carry it on past the hole", and that is a
different thing. A session that never showed a picture is not the session the picture is
from: what is on screen belongs to an older one, and its stretch is not the one that
stopped. So the carry-on started from the *picture's* moment and went to the next recording
after it - seventeen hours, in the report that found this - the instant the seek was
refused, which reads as the cursor springing back to where it came from.

The two finishes are told apart by the reason the pipeline already carries: a clean finish
has an empty `detail`, a hole has the box's answer in it. A hole-finish now clears the
moment asked for and leaves the picture where it is - the seek is refused, and the cursor
goes back to the picture rather than being carried seventeen hours forward. Only a clean
finish carries the picture on.

### The frames of the session being left

`caught_up` asks one question - has the picture reached the moment asked for - and a frame
from the session a seek is *leaving* answers yes whenever the seek went backwards, because
every one of them is later than the moment asked for. `start_seek` sets the moment asked
for and did not set the picture being left, so the guard that exists for exactly this
(`pending_from`, one frame) was not even armed on the path a new range takes. With a key
held down and a step of nearly five hours, the cursor went to the old picture, the next
step was made from there, and the strip jittered between two days for as long as the key
was down.

A frame carries no name, but it carries a place: the old session's frames are at the moment
the seek left, the new one's at the moment it asked for. A frame nearer the former is not
an arrival. That also covers the frames the old session publishes *after* the one the seek
left - the equality test caught one of them and let the rest through.

### A step back stops at the oldest picture

Holding the left arrow at the widest width - a step of nearly five hours - walked the
cursor to within an hour of the first file and then stopped, pressing and pressing: the
step landed before the list's first file, the seek asked about that moment, the box
answered nothing, and the cursor went back to the picture it had started from, so the same
press did the same thing again. The far left of the band was unreachable.

A step back is now held to `segments.first().start`, and a landing already at
the picture is no step at all (`step_landing` answers `None`): a held key would
otherwise seek the same fragment ten times a second. A step *forward* is not held this way
- past the last file is a recording the box has not listed yet, and the read is the right
answer.

Held to that alone, the first file became a wall in the other sense: the list is what has
been *read*, so on a recording opened a day back its first file is not the recording's
first file, and the key stopped there with three days of history behind it and nothing
asking for it. The edge is provisional, and a step that stops on it is answered with a read
of its own - `step_by` calls `read_before_the_list`, and the section below is about why it
cannot be `read_older`. That walk leaves `oldest` alone: it is where a *step* stops, not
where the recording begins, and a read from anywhere else may still find more behind it.

### The window has to move before the read can

The read that answers a step at the list's edge cannot be `read_older`: that one fills
the strip's window, and the window is centred on the cursor - which is exactly where the
step has stopped. The window only moves when the cursor does, and the cursor only moves
when there is something to step to. At the second-narrowest width the window reaches five
minutes back, the five minutes are already covered, `read_slice_back` answers `None`, and
the strip's left edge is permanent.

`read_before_the_list` asks from the list's own edge instead: the day before it, then the
day before that, walking back over ground already asked about. Two details make it safe.
The range never *includes* the list's first file, because an answer that held it would be
read as "the recording begins here" and the strip would declare its left edge to be the
beginning of history. And the walk is bounded at a week (`STEP_HISTORY`): a hole wider than
that is a day the calendar is for, and an unbounded walk is a request every few hundred
milliseconds for as long as the key is held.

The first version of that walk asked for `[frontier - a day, first - 1]` and called it "a
day a request". It is not: `first - 1` is the list's edge, so every request spans everything
already asked about *plus* the new day, and the log shows it - 97k seconds wide at the first
press, 304k by the sixth, eight days at the bound. Nothing breaks, because `cover` merges
what it is told and `dedup_by_key` drops the files that come back twice, but the box is
serialising forty thousand rows to answer a question it answered before. `read_slice_back`
is the helper that already means "the uncovered slice beside the band", and with it the
request is a day wide however far the walk has gone.

### A drag to the last second of a stretch

`start_seek` began a session at the moment asked for, held only to the range's own
start - deliberately, because at the live edge the playlist reaches past the range and a
clamp to the range's end brought the picture back a second. But the *segment list* ceils a
file's end while the playlist's fragments stop a fraction of a second short of it, so the
last second the list names can be a second with no fragment behind it. A drag that landed
there - `nearest` takes a drag to the end of a stretch to exactly that second - began a
session at it, and the box answered "nothing recorded at that moment". With the picture
never moving, the cursor went back to where the drag had started: a drag that looked
refused.

The bound is the playlist's own end, not the range's: `served_begin` holds the moment to
`starts_at(fragments.len()) - 1` and to the range's start, and neither is in the way at the
live edge, where the playlist is the thing that reaches further.

That last claim was wrong in the way that matters. At the live edge a playlist is short of
the segment list by however long it has been since the recorder cut - fifty seconds, in the
report - and it is short because the fragments are *still to come*, not because they do not
exist. Clamped to the playlist's end, a drag to the end of the band landed fifty seconds
earlier and then played forward through them: the band's end was unreachable, and the
picture took half a minute to arrive at the place the finger had already pointed at.
`served_begin` now takes the moment as it is when the moment is at the live edge
(`at_live_edge`), and the clamp is only for a stretch whose file the box has closed.

The same answer now comes from the other side of a drag into a hole: `segments_arrived`
used to drop the seek and leave the cursor on the picture, which is right for a step - a
step never lands in a hole now, see [`across_hole`] - and wrong for a finger, which means
"the closest picture". It goes to [`nearest`] instead.

### Two rounded ends meeting are two caps

The band's last stretch was drawn as itself and then a second rectangle from its end to
`recorded_to`, and the two of them meet at exactly the same place - so there is no gap, and
the picture still read as a band in two pieces with a gap between them. `CornerRadius::same(2)`
rounds all four corners of both, and two caps curving away from the join leave a notch
between them that is wider than the band is thick when the piece added is only a few seconds
wide. At the live edge that piece is a few seconds wide, and it is at the end of the
recording - where the viewer is looking.

The last stretch is drawn as far as `recorded_to` in one rectangle now. It is worth
remembering that this is not a rounding error or a gap in the data: it is two adjacent
rounded rectangles, and any drawing that adds a piece to a band has to merge it rather than
butt it against the end.

### The marks were the window's, and nothing kept them the window's

The event list was read when the recording opened, when a drag was let go of, when the
width changed and when a day was picked - four deliberate moments - and the strip was
drawn from it every frame. But the window is not still between those moments: the strip
slides under a cursor that does not move, so playing forward uncovers new time on the
right continuously, and a picture that carries on past a hole lands on a window a night
away. `read_strip` kept the *segment* list as wide as the strip every frame and had no
event read at all, so the band grew and the marks did not: the marks of the stretch being
watched slid off the left edge and nothing appeared behind them.

What the event list is now is the marks of one window, and the window it is the marks of
is asked for every frame - the same read the four deliberate moments make, with a wait on
it. Three things make that safe rather than a request a frame.

The ask is always the window *and a window either side*, never just what is uncovered.
That is what lets an answer replace the list: a list that is its own window's marks
cannot lose one that is still on screen, which the union of the obvious fix would have
had to be pruned to avoid - and pruning the list without pruning the cover is a mark that
disappears while the cover still says it was asked for.

The wait is on the widest *uncovered gap*, not on "is the window covered": a window held
to the clock is never covered, because the clock moves, so the second test is a request a
frame at the live edge and a request a key repeat while a finger slides the strip.

And the wait scales with the window. Ten seconds is a twelfth of the narrowest strip and a
hundredth of a pixel of the widest, where asking for two days of events every ten seconds
is a box asked for nothing: at a day's width the wait is a fifth of an hour. A mark that
arrives that late is a mark nobody could have seen arriving, and a deliberate read - a
drag, a width, a day - has no wait at all.

### The 32-bit package, and what a "universal" APK would have cost

A box can have a 64-bit chip and a 32-bit Android, and most cheap TV boxes do. The ABI
was the only thing keeping the viewer off those: nothing in the code is 64-bit-specific,
and `cargo ndk -t armeabi-v7a` built the library first time in three and a half minutes,
OpenH264 and `ring` and wgpu included. The library is 11.1 MB against 15.4 MB for arm64,
and the package 12.2 MB against 16.8.

Two packages rather than one carrying both. One file with two `lib/<abi>/` trees is
what AGP calls "universal", and it is 28.7 MB - every download carrying a library the
device cannot load, under a word that reads as "works anywhere" while the app ships two
of Android's four ABIs. Two files, each named for the ABI it holds, is what the existing
`build-android.ps1 -Abis` naming already did: it only needed to loop.

Measured on the Shield-class box, which is arm64: the `armeabi-v7a` package **installs
and runs there**, as a 32-bit process (`primaryCpuAbi=armeabi-v7a`), nine channels
decoding in hardware with `errors=0`. So the ABI mismatch is only refused in one
direction - a 32-bit system cannot run the arm64 package (`INSTALL_FAILED_NO_MATCHING_ABIS`)
- and a 64-bit system running the 32-bit one is not an error, just a 32-bit address
space. That is worth knowing before writing "pick the right one or it will not install"
in the notes: half of that sentence is true.

The graphics floor does not move with the ABI. The Mali-450 boxes that most need a
32-bit build are the ones with OpenGL ES 2.0 only, and no package makes them draw.

### An event that is still happening is not a second wide

The report was the live edge of a recording: walk in front of the camera and the band that
grows on the right has no event colour on it. The guess was that the box had not written
the event yet, so the band was drawn before the event existed and the event was lost.

Half of that is right, and it is not the half that matters. Frigate leaves `end_time` null
while an event is *going*, and the parse collapsed such an event to `(start, start + 1)` -
"it is a moment, and a moment is a second wide on the strip". At the default width a second
is a pixel; at a day's width it is a hundredth of one. Every event a viewer makes by
walking in front of the camera is going while they make it, so the band stayed empty until
the event was over - and then drew a mark they had stopped looking for.

Nothing was lost: each read asks for the window and a window either side, so the next one
covers the event's start again and the answer replaces the list with the event's real
span. The delay is the wait between reads (`LIVE_SLICE`, or a 64th of the window on a wide
strip), not for ever. See [`events_to_ask`] in `monitor_gui`.

What was wrong was the span. An event with no end ends where the *question* did - the
upper bound of the read, which is the moment the strip was asked about - so the mark grows
with each read instead of being a second. It grows in steps of the wait between reads,
which is what a mark on a live edge is: a second's worth of colour arriving every ten.

### The import a television build has nothing to hand to

The report was an import button that answered "no app can do that". The box - an onn 4K Plus,
Android 14, and the reason the 32-bit package exists - has no `DocumentsUI`, and, unlike a
phone with it removed, not a single `DocumentsProvider` behind it either:

    pm list packages | grep documents        -> nothing
    cmd package query-providers DOCUMENTS_PROVIDER -> nothing
    cmd package query-activities ACTION_OPEN_DOCUMENT -> Stubs$DocumentsStub only

The last line is the trap. `com.android.tv.frameworkpackagestubs` is Android TV's stand-in for
the apps a build leaves out: it *answers* the intent, so `queryIntentActivities` is not empty,
`resolveActivity` is not null, and `startActivityForResult` does not throw. It opens nothing.
Installing a `DocumentsUI` would not help either - the roots a picker lists come from
providers holding `MANAGE_DOCUMENTS`, which is `signature|privileged`, so a copy from anywhere
else is an empty window.

So the viewer draws its own: the dialog the desktop has always used, egui inside this window,
which needs no activity, no provider and no permission behind it. A third-party egui file
dialog was moved from the desktop-only dependencies to the common ones for that - it is pure
egui and compiled for `armv7-linux-androideabi` without a change. That library has since been
replaced by the viewer's own window; see the update at the end of this section.

It starts in the app's own folder on the shared volume,
`/storage/emulated/0/Android/data/<package>/files`, which is the one place a transfer can put a
file the app may read back: `WRITE_EXTERNAL_STORAGE` is capped at `maxSdkVersion="28"`, so on
Android 14 the app has no external-storage permission at all, and `Download/xgview` - which it
can *write* through `MediaStore`, and had - cannot be read back by it.

Two things cost a cycle. The dialog is drawn over a panel that is still drawn and still taking
presses, and a touch screen sends the press and the release in different frames: the press
answered the dialog, the release landed on the control behind it - the very button the dialog
was opened from - and the import dialog came straight back. `file_dialog_answered` marks the
frame that takes an answer so a request in it is dropped.

And the about panel's tab strip overflows at 1080p once a device has ten cameras: `摄像头(10)`
is wide enough to push `关于` - and with it the import button - off the right edge. That is why
the button had to be reached with the remote's arrow keys, and is worth a look on its own.

**Update (2026-11-12)**: the third-party file-dialog library named above is no longer used.
Import and export now share a file window drawn in this crate (`app/file_picker.rs`), walked by the same
navigation layer as the rest of the interface so a remote can use it; on Android only the
import opens that window, while an export writes into the public `Download/xgview` folder
through the activity. The dependency, the SAF system-picker shortcut and the `file-dialog-*`
translation keys have been removed. The paragraphs above are kept as the record of why the
native dialog could not be used on a television build.

### A magnification that costs a page of sessions, and a 100 ms deadline that is not a delay

The report was a tile that would not come back after a magnification: slow, jittery, and still
wrong a minute later - on a 32-bit television box, and nowhere else. The chain turned out to be
three steps long, and only the first one is about magnification at all.

**A magnification parks the page.** `Scheduler::schedule` gives a magnified viewport one live
channel and suspends the rest, which is right for watching one camera. It is wrong for looking
at it: `zoom_out` then restarts every one of them - `changes=9`, nine `starting channel` lines in
the same millisecond - while the session of the magnified channel is being aborted, and `abort`
is not synchronous. Measured on the box: the first pictures of the nine arrived over 4.2 s, the
last at 5.0 s, against 2.1 s for the same nine from a cold start. The overlap is what costs.

**The box was already at the codec's edge.** Twelve seconds of the grid with no magnification at
all - no zoom, no page turn - held eight `no output buffer available`. `AMediaCodecDecoder::decode`
gave the codec a fixed 100 ms to hand over an input buffer, and dropped the access unit when it
did not. That drop is not one frame: H.264 cannot be resumed past a picture the codec never saw,
so the channel stays blank until the next IDR, seconds later.

**And a stall is expensive.** A picture that has not come for 30 s (`STALL_HARD_TIMEOUT`) ends
the session, and a session that never showed a picture waits `first_frame_delay_ms` = 5 s, then
9, then 16. So a channel knocked over by the burst cycles: 35 s frozen, ~15 s waiting, reconnect,
frozen again. That is the minute and a half. Nothing about it shows on a machine whose codecs
answer in 5 ms - the first step of the chain never fires there.

Two changes, one for each end of it.

**A magnification holds the page for ten seconds.** `Scheduler::park_others` starts `false` on
`zoom_in` and the viewer puts it back after `ZOOM_PARK_GRACE`; `zoom_out` puts it back itself, so
a magnification left by a group switch or a page turn is covered too. While it is held, the
magnified channel is the only one on its main stream - the stream choice is per channel now, not
one flag for the schedule - and the other eight stay on their subs. Measured: a look and a step
back is **two** `starting channel` lines, one main and one sub, where it used to be eighteen. A
long look still parks, and still pays for the page on the way out; it just does not starve.

**The wait for an input buffer grows.** `monitor_codec::wait` holds the policy and the tests;
the decoder retries up to three times while the ceiling doubles, 100 ms to 500 ms. The ceiling is
an upper bound and not a delay - a buffer that is there is taken on the first, non-blocking call -
so a machine that keeps up stays at the floor and behaves exactly as before. Measured after: a
long look and back is nine `starting channel` lines, **zero** buffer failures and **zero**
stalls, where the same sequence used to hold six and one.

`WAIT_MAX` is 500 ms because a 5 MP stream on this box measured 400 ms at its slowest, and a
codec that has stopped should give the picture up rather than block the channel for a second.

### The jitter was two sessions on one channel, not a slow restart

The report that came back after the grace and the growing wait went in was the one that
mattered: the tile did not just come back slowly, it came back **wrong** - the picture
alternating between 1920x1080 and 640x480, frame by frame, for a minute at a time. That is
not a restart being slow. That is two publishers.

The log said so once it was asked. `FrameStore` had no notion of who owns a channel, so a
temporary line on a size change showed the alternation with both sessions' own counters:
`1920x1080 ... sequence=137`, then `640x480 ... sequence=1`, then `sequence=146`, then
`sequence=40`. Two counters climbing, one channel.

The cause is `JoinHandle::abort`, which cancels a task at its next await point and nowhere
else. A task inside `AMediaCodec_*` - or simply not scheduled, because the box's few worker
threads are all inside decoder calls - keeps running. The task-end marker added for this
showed the aborted session ending **9 s** after it was replaced (`lived=103.6s`, ended by its
own stall timeout, not by the abort). For those nine seconds it went on decoding its 1080p
stream and publishing over the new session's 480p ones.

The fix is not to wait for the abort. A channel has one session, and that is now an invariant
of the stores rather than an assumption: `FrameStore::begin` and `StatsStore::begin` hand the
channel a generation, `Sinks` carries it into every session, and a picture or a sample
published under any other generation is dropped. The old session can run as long as it likes;
nothing it produces lands.

Measured on the box, magnification held for 15 s and then left: size changes per switch went
from **22** (and 68 in another run) to **1**, the real one - the new sub session's first frame
replacing the held main one - with 0 `no output buffer` and 0 stalls.

So the two earlier changes stand on their own account - the burst of nine restarts and the
100 ms deadline are why the wall took five seconds and starved decoders - but neither of them
was ever going to fix a picture coming from two places at once.

### The generation, and the sample it must not silence

The first cut of the generation above bumped it in `StatsStore::clear` as well, on the
reasoning that a cleared channel is nobody's. It is not: `run_channel` clears its own sample
between attempts - "the attempt is over, so its measurements are too" - and goes on measuring
under the same token. So the first reconnect a channel had revoked its own claim, and from
then on every sample it published was dropped.

The picture was unaffected, which is what made it look like something else: frames come through
`FrameStore`, whose generation is only bumped by `begin`. So the tile kept moving while its
numbers froze - `fps` and `kbps` stuck at whatever they were, and the band that says
"switching to the sub stream, holding the last frame" never came down, because only a sample
from a session that produced a picture clears it.

`clear` now drops the sample and nothing else; `revoke` is what ends a claim, and it is called
where a channel is parked and nothing takes it over. Measured after: a switch to the sub stream
and three samples over six seconds - 20.44 / 18.56 / 32.99 fps, 563 / 447 / 808 kbps, the band
gone on the first of them.

### One token, not two counters

The second cut of the generation kept a counter in each store and bumped both in
`spawn_channel`, handing the session only the pictures' one. They agree until the first time a
channel is parked: `revoke` moves the numbers' counter and not the pictures', and every session
after that publishes numbers under a token the store no longer holds. The channel then shows a
moving picture with `--fps`, `--kbps`, and the band that says it is switching streams stuck over
it - which is exactly what a magnification to the main stream looked like.

`StatsStore::begin` now takes the token instead of making one: `spawn_channel` asks the pictures
for it once and hands the same number to the numbers. A test covers the cycle - measure, park,
take over, measure again - because the failure is invisible until a channel has been parked once.

Verified on the box: magnified to the main stream, 1920x1080 at 16.54 fps, 1544 kbps, no band;
back to the grid, and the three tiles that had been parked read 25.24/20.37, 28.84/20.49 and
20.78/14.96 fps two samples apart - all measuring.

### Four threads, nine sessions, and a decoder that blocks

The tile that sat on "stalled for 35 s, giving up" after a magnification was the last piece. The
capture around one magnification and its exit held the numbers: 25 `no output buffer available`
in the burst, then two channels failing - one on its stall deadline, one on an RTSP line the
server cut. Raising the decoder's starting wait made it **worse** (63), which is the clue that
the wait was never the problem: it blocks the thread the session runs on.

`worker_threads()` was `cores.clamp(2, 8)`, and the box has four cores. Nine sessions each spend
part of every frame inside `AMediaCodec` - and a thread inside `AMediaCodec` is not reading its
socket, not checking its stall deadline, and not letting the other eight run. In the steady state
that is merely tight; when eight sessions open at once it is fatal, and the failure looks like
channels that have stopped receiving when they have only stopped being scheduled.

Blocked threads cost no CPU, so the count is now twice the cores, `clamp(4, 16)`. Measured on the
same magnification-and-exit: `no output buffer` **25 → 0**, `session failed` **2 → 0**, and the
nine tiles come back with numbers on them.

The lesson to keep: on this pipeline a long wait inside a decoder is not a cheaper drop, it is a
borrowed thread. `wait::WAIT_MAX` is a ceiling for a codec that is busy, not a budget to spend.

### The guard that silenced the survivor, and the task that ended unannounced

The generation guard above was the wrong shape, and the next report showed it: a tile black
under "reconnecting", its countdown frozen, while the log held a session for that channel
decoding forty pictures every two seconds. The guard had done what it was told - the newest
session owns the channel, everything else lands nowhere - but the newest session had died and
the one still running was the one it was told to ignore. Two publishers became no publisher.

What had to happen is that the old session *stops*, not that its work is thrown away. `abort`
cannot be relied on for that - it cancels at an await point, and a session is inside
`AMediaCodec` for hundreds of milliseconds at a time - so the channel now carries a `stop`
flag, set before every abort, and every session checks it between packets and returns. The
generation machinery is gone with it: nothing needs to be silenced once the loser leaves.

The second half of the same report was a channel with **no session at all**: forty-five seconds
with not one log line for its index, and a page turn - one `Suspend` and one `Activate` - brought
it back instantly. A task that returns leaves its channel in the supervisor's map with nothing
running: no retry, no countdown, no event. Nothing notices, because nothing is told. So the
supervisor now asks every two seconds whether a channel's task has finished, and starts it
again from the endpoint it was last given. Two endings are deliberate - a recording reaching its
last frame, a camera that will not be talked to again - and both set a `done` flag that the
watchdog respects.

Measured after: nine tiles live, `session failed` 0, watchdog not needed in the twenty seconds
observed. Camera 4 still gets its stream closed by the peer now and then - that is the server -
but the channel comes back on its own instead of leaving a black tile.

### The picture was there all along, under the panel

The health line added for exactly this settled it in one reading: the channel whose tile was black
under "reconnecting" reported `alive=true, pictures=208` for ten seconds - twenty a second, the
full rate. The pipeline was fine. The tile was not drawing it.

A tile in `Reconnecting` paints an opaque pending canvas with a spinner over the whole body - the
right thing while there is nothing to show. What clears it is a `Streaming` state, and the RTSP
session only sent one when it recovered from a *stall within its own session*: a session that had
been cut and opened again started fresh, `stalled_since` was `None`, and its first picture
announced nothing. So every reconnect left the canvas up for ever, over a live picture. The other
session kinds had the `announce_streaming` helper for this; the RTSP one did not use it.

The first picture of a session now announces as well - `!self.stall.running` before the deadline
learns there was one - which is the same event a recovery sends, one per session.

Measured after a magnification and its exit: nine tiles live, and the health lines read
`pictures=199..214` per ten seconds throughout.

This is what the last four rounds were chasing. None of them were about this: the cooperative
stop, the watchdog and the health line are all worth keeping - the first two fix real ways for a
channel to end up with nothing running - but the black tile was a state that was never
announced, and the tile was honest about it.

### The held frame was two publishers, and it took an A/B to say so

"Switching back always goes black now" - and it was true, but not for the reason it looked. An
A/B settled it: the same magnification and exit on the build from before this work, one screenshot
a second, read `640x480, 1920x1080, 1920x1080, 640x480, 1920x1080, 640x480`. The old build never
went black because it never stopped the session it was leaving - the "held frame" was the previous
stream still publishing over the new one. The gap was always there; the overlap hid it.

So the fix is not to bring the overlap back. `holds_last_picture` was the wrong shape: it held the
picture only for a recording being seeked, and every live channel went to the opaque pending
canvas the moment it was opening or reconnecting - which is every stream switch, and every stream
that is cut and comes back. It now holds whenever there is a picture and the channel is opening
(`Connecting`, the switch and the seek), or reconnecting and live. The corner already names the
state, and a panel over a picture the viewer already had costs them the picture and tells them
nothing new. A recording is still the exception on a failed attempt: a seek that does not come back
has to say so rather than leave a still frame sitting there.

Measured after: one second after the exit, tile 4 shows the main stream's last frame under
"switching to the sub stream, holding the last main frame"; two seconds later it is the live sub
stream at 640x480, and the nine tiles read 19-26 fps throughout.

### Open: the decoder's own geometry is not the same twice

A camera with a colour picture (the rest are night-vision grey, where a wrong chroma is invisible)
shows blocky magenta after a magnification and back - and only sometimes. The numbers say why the
"sometimes" is there, and not yet what to do about it.

`AMediaCodec` reports where it put the chroma plane as `stride` and `slice-height`. For the same
640x480 stream, opened twice, one here reports:

    640x480  stride 640  slice-height 512  capacity 491520   chroma at row 512  (picture correct)
    640x480  stride 640  slice-height 600  capacity 460800   chroma at row 600  (blocky magenta)

The second cannot be followed literally - 600 + 240 chroma rows is 840, and the buffer holds 720 -
so the chroma offset now falls back to `stride * height` when the reported one leaves no room. That
turns a read past the end of the buffer (which drops the frame entirely) into a picture, but the
picture is still tinted, so the layout of those sessions is neither 480 nor 600 as this reads it.

What would settle it is one raw buffer: dump the first frame of a session whose `slice-height` is
not the padded height, and look for the run of 128s that is the chroma. That is a file and an
afternoon, not another guess.

### The colour was planar, and the buffer size is what says so

The open question above was answered by the dump, and not by the offset. Two files - one from a
session whose picture was right, one whose picture was green-magenta striped - decoded by hand:

    491520 bytes  = 768 rows  luma 480, rows 480..511 all zero, chroma at row 512   (interleaved)
    460800 bytes  = 720 rows  luma 480, then smooth colour all the way down         (planar)

`460800` is exactly `640*480 + 320*240 + 320*240`: luma, then U, then V - **I420**, two planes of
their own, not one interleaved plane. Decoded as I420 the striped frame comes out clean, and as
NV12 it comes out striped. The same 640x480 stream, from the same box, one session to the next.

`color-format` is no help: it says `YUV420Flexible` (0x7F420888) for both. What distinguishes them
is the size of the buffer the codec hands over, so that is what is read - once, on the session's
first picture, because the buffers are not all the same size and deciding per buffer flips between
the two readings. A session whose buffer fits neither is given up rather than drawn in colours that
are not there.

Measured after: a magnification and its exit on the colour camera, twice, both landing on the
planar session - `slice=600 capacity=460800` - and both with the room's own warm colours.

The dump is kept, `monitor_codec::dump`, one picture per distinct geometry into the app's own
folder: it is what turned a week of guessing into two files and ten minutes.

### The fragment nobody asked for until the picture had run out

*Landed 2026-11-07, in 2.2.9.*

A recording felt choppy, and twice as choppy at double speed. One cause was the
join between two fragments: the picture stood still for as long as a fragment
took to arrive, once per fragment, and then caught up by playing the backlog as
fast as it could - a freeze and a jump every ten seconds at normal speed, every
five at double.

**This is not the whole of it, and not the largest part.** Reading ahead was
worth doing and is kept, but the picture stayed choppy after it: the same box
gives 1080p **20 pictures a second** on the path this application reads pictures
back through, and the recording is 25.83. That is the wall the rates run into,
it is not in this file's scope to fix, and it is written up in
`priv/docs/playback-decode-cost.md` - read that before touching pacing again.

**Measured first.** One fragment of `cam_living_room` (10 s, 1080p, ~2.3 Mbps) is
2.40-2.88 MB, and the box - 802.11ax, 1080 Mbps link, RSSI -38 - pulls 3.1 MB in
275 ms, adb's own startup included. So the stall was ~200 ms a fragment, and the
arithmetic that matters is not the size of the stall but how often: a fragment
plays for ten seconds at 1x and five at 2x.

**Why it was serial.** `complete_groups` hands over nothing until a `moof` and
the `mdat` it describes have both arrived, so a fragment is played only once it
is whole in memory. And the next fragment was asked for when `next_chunk` was
called for it, which is after the last sample of the current one has been shown.
`Ahead` - one fragment fetched on its own task - already existed, but only
`prefetch` filled it, and `prefetch` is only called from `take_hint`: a finger
dragging the timeline. Normal playout had no read-ahead at all.

**The fix is one fragment of lead.** `fetch_ahead` is called where a fragment is
opened and where one is taken from the slot, and starts the fetch of the fragment
after it - which then has that fragment's whole playtime to arrive in. Two rules
keep the slot honest, and both were bugs waiting to happen:

- **A fragment still ahead of the reading is never displaced.** It may be the one
  a finger dragged to, and a seek is more urgent than a fragment ten seconds
  away. A drag costs the read-ahead one fragment, not the seek its bytes.
- **A fragment behind the reading is dropped, and so is one a jump does not land
  on** (`jump_to`). Left in the slot it would be the reason every read-ahead
  after it is refused, and every join would stand still again until the reading
  walked back past it - a seek would have made the rest of the recording choppy.

**Measured after**, on the same box, the log line `STOOD_STILL` (120 ms, one
debug line per join: "the recording had nothing to play") as the instrument:

| rate | watched | stalls at a join | left |
|---|---|---|---|
| 1× | 120 s | 0 (116 s of it one unbroken session, ~11 joins) | 3, all a seek or a new range: 128-497 ms |
| 2× | 100 s | 0 (~20 joins) | 0 |

A seek still pays for its fragment - 1832 ms for a moment inside a stretch the
box had to cut - and that is the next thing to look at if a drag ever feels slow
again. It is not the same problem: a seek is a moment the viewer asked for, and
the picture is supposed to change under it.

Four tests hold the slot: the fragment after the one opened is fetched, one ahead
of the reading is kept, one behind it is dropped, and a jump keeps only what it
lands on.

## 71. A picture on a surface of its own

*Landed 2026-11-08, in 2.2.11 to 2.2.26.*

A 1080p camera on the onn 4K Plus played at 18.6 fps and the speed control did
nothing. The wall's nine 640x480 pictures were fine. Everything about that points
at the codec, and the codec was not the problem.

**The cost was the trip through the CPU.** This backend decodes into byte buffers:
`AMediaCodec_getOutputBuffer`, then a copy of the pixels into a texture, then
`releaseOutputBuffer`. Timed per call over 60 frames, a 1080p stream spent 34.7 ms
in `releaseOutputBuffer` and 16.1 ms in `dequeueInputBuffer` - 50.8 ms against the
38.7 ms a frame is given at 25 fps. Nothing in this codebase can make that faster,
because it is the price of asking the CPU for pixels it does not need. The
`AMediaCodec_getOutputBuffer` call is 15.9 ms on its own, and keeping the pointer
across frames only moves the cost into `releaseOutputBuffer` (17 to 34.7).

**Nor was the memory slow.** `AHardwareBuffer_allocate` with `CPU_READ_OFTEN` moves
863 MB/s on this box - the gralloc heap is fine. An `AImageReader`'s buffers move
33 MB/s, and five different `usage` combinations changed nothing. So the reader
cannot be the way to get a picture back either; the only way is not to take it
back at all.

**Which is what a video player does.** `AMediaCodec_configure` takes a window, the
decoder renders into it, `releaseOutputBuffer(index, true)` hands the frame to the
compositor and the CPU never sees it. A 1080p picture then costs 3.0-3.7 ms a
frame - `packed=0`, `pack_ms=0`, `copy_ms=0`, and the speed control works because
there is time left over.

**The wall could not simply become see-through.** The picture has to be under the
UI and the UI over the picture, and every arrangement that gives one of them alpha
failed on this chip: Vulkan offers only `Inherit` as a composite alpha mode and GL
only `Opaque`; `ASurfaceControl` is null on a `NativeActivity`'s window;
`WindowManager.addView` with a child window takes the activity's input channel away;
`addContentView` hands the window's surface to the framework and the wall goes
black; `Window.takeSurface` plus any view at all destroys the surface two
milliseconds later.

**So the answer is one more surface, not one more alpha.** Three rectangles, stacked:

```text
SurfaceView 3 (top)     the overlay  full screen, egui: the bar and the corners
SurfaceView 2 (middle)  the picture  full screen, the decoder renders into it
SurfaceView 1 (bottom)  the wall     full screen, egui
```

The overlay started as an opaque strip along the bottom carrying the bar alone, and
grew into a see-through full-screen layer that carries everything the wall would draw
over the picture - see below. What did not change is the order, and the order is the
whole trap: the picture goes in **after** the wall, because the wall cannot be
see-through and so must be covered. The first version added the picture first and the
screen was black.

**And then the overlay's own surface turned out to be see-through after all.** The
rule above is about the codec's surface: the Amlogic component refuses to be
configured on `RGBA_8888`, which is why the picture's `SurfaceView` is `OPAQUE`. The
overlay has no codec behind it, so `setFormat(TRANSLUCENT)` gives it `RGBA_8888`, wgpu
reports `supported_alpha=[Inherit]` and `alpha_mode=Auto`, and a frame cleared to
alpha 0 is blended away. The bar is a translucent pill over a full-height picture
instead of a band cut out of it.

That is what let the same surface carry the corner display as well: the picture is on
a surface *above* the wall, so the wall's own corners are painted where nobody can
see them, and the overlay's copy is the one on screen. It is drawn by the same
`grid::osd`, from the same tile, in the same place on the picture.

**What did need a JNI call was the picture's own view.** A `SurfaceView` keeps the
last frame it was given and is drawn over the wall, so one left standing after a
return to the grid covers it with a still picture - nine channels decoding and a
frozen living room on screen. Nothing can clear that buffer (it is the codec's, on a
surface that has to stay opaque), so the view itself moves out of the way, and the
frame loop tells it when.

**Two egui contexts need two renderers.** A surface is a rectangle and can only show
the bar if the bar is all that is drawn in it, so the bar gets a context whose whole
screen is the strip. That context numbers its font atlas `TextureId::Managed(0)`
exactly as the wall's does, so one `egui_wgpu::Renderer` shared between them has the
second atlas land on the first and the wall's text comes out as the bar's. Each gets
its own; the layout is `tilebar::layout` either way, with the strip's rectangle in
place of the picture's.

**The ring has to be carried across, and the bar has to be laid out where it is
pressed.** Two things the paint cannot work out for itself.

*The focus.* egui draws the ring for whatever its own memory says has the focus, and
the focus lives in the wall's context - the one that reads the arrows. So the strip's
context is told the wall's focused id every frame before its own, and its copy of the
bar lights the same control. Without that the bar comes up and nothing on it ever
lights, because nothing in the strip's context has ever been pressed.

*The rectangle.* The strip is a rectangle at the bottom of the screen, but the bar is
laid out against the **picture** - that is what the wall does, and the wall's copy is
what takes the presses. So the picture's rectangle is passed in shifted by the strip's
height, which puts the bar in exactly the place the wall's copy sits rather than in a
second layout that happens to agree. It did agree, for a bar docked to the bottom
edge, and only because the strip's height and the margin happened to cancel out.

**The strip is 360 px deep, and nothing is lost by that.** A recording's bar in
landscape is twelve controls on one line and a row of times under them: 109 points
plus the 12 it keeps from the edge. A 140 px strip could not hold that, so the
timeline was refused and a recording's bar came up without one. The strip is
see-through, so the extra depth is picture - the bar is docked to the screen's edge
wherever the strip starts - and the row is drawn by the same `draw_timeline` the wall
uses, in the row the strip's own geometry put there.

**Three traps cost time and are worth knowing.**

*The box's graphics stack wedges.* After enough application restarts a surface stops
offering a config at all - `the surface has no default config at 1920x1080` - and it
does it for a build that has already run, so it reads as a regression. `adb reboot`
brings the same APK straight back. **A surface that will not take a config is the
device, not the code**, and a whole afternoon went into a three-surface experiment
that was declared inconclusive for this reason and was in fact working.

*`AImage_getPlaneData` reports the U plane one byte short.* At 1080p the length is
1036799, not 1920*540. Reading the last row as `row*stride + width*2` walks off the
end, the frame is dropped, and the log shows `packed` climbing while the picture
stands still - which reads as "working but slow". **Look at whether the picture's
timestamp is moving before believing an fps number.**

*`AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE` is -30001*, not `0x80000001`. It is in
`NdkMediaError.h`, and the wrong value means every ordinary "not yet" is treated as
a broken reader.

**What the magnified view costs the wall.** The wall is not composited at all in the
magnified view - `dumpsys SurfaceFlinger` lists two layers, the picture and the
overlay - because the picture's own layer is full screen and opaque, so it covers the
wall completely. Everything the wall would draw over the picture therefore has to be
drawn by the overlay instead, and it is: `draw_overlay_only` paints `grid::osd` from
the same tile, in the same place on the picture, whether or not the bar is up. That
includes the `DateTime` corner, which reads `tile.clock` - so the camera's own
timestamp burned into the stream's top-left is no longer the only one on screen, and
ours lands in whichever corner the OSD layout puts it in.

**What was open when this section was written is closed now.** A device whose
surfaces offer nothing but `Opaque` suspends the codec's surface path for good
and lets the wall draw every frame, the OSD and the bar itself - slower, but a
picture instead of a black rectangle. A portrait alias starts the same front
end upright, and the orientation button turns it in place; the rotation switch
suspends the surface path only while it is on. Pinch, one-finger pan and the
aspect switch move the picture's own view. A hardware keyboard types into fields
and keeps F1/F2/F11, and the loop waits for egui's next repaint instead of
compositing an idle wall sixty times a second. See
`priv/docs/android-surface-plan.md` §25.

## 72. A second look at the clock, the codec and the sound

Three passes over the whole of the live-view work - one over the picture's
clock, one over the decoder and what reaches the surface, one over the audio - each read
against the diff and against the device logs it was meant to explain. Seven
things were found. Five are fixed here; the other two are written down below
because writing them down is what stops them being lost.

**A refused option was remembered on the strength of the wrong failure.** The
fallback restored in §9 remembered `low-latency` as refused on any
`CodecError::Configure`, which also covers `AMediaCodec_start`. A start that
fails for an unrelated reason - this file already records a tenth channel on an
Amlogic box doing exactly that - would take the option away from every channel
opened after it, for the life of the process, and put the doorbell back to
arriving eight pictures at a time. The two steps are apart now: `configure`
leaves a codec unstarted, and `open_session` starts it after the retry decision
is made, so a refusal is only remembered when a session that did *not* ask has
configured successfully. Measured again: the GRL-AL10 logs one ask, one refusal
and then only `asked=false`; the Shield logs nine asks and no refusal.

**Giving up a picture broke the ones behind it.** The queue's ceiling gave up
the oldest picture that was not a key frame, on the reasoning that the key frame
would carry the ones after it. In a P stream every picture but the newest is
predicted from the one before it, so what was actually left was a key frame,
a run of orphans, and a decoder waiting for the next IDR to show any of them.
The cut is now at a key frame: the run before the first key frame with another
one after it goes, and what remains starts on a key frame and carries its own
chain. When only the first picture is a key frame, nothing here can be given up
without orphaning the rest, so the newest goes instead and the crowd rule deals
with a queue that stays deep. A test with two key frames and fourteen pictures
checks that the cut leaves a decodable run, not just a non-empty queue.

**Thirty frames a second sat three milliseconds from the replay threshold.**
`LIVE_FEED` was thirty milliseconds, and a thirty frame stream is thirty-three
and a third: a smoothed estimate that dipped could read a live camera as a
replay, which for a decoder that returns pictures in batches throws away all
but one of each. The threshold is twenty - still far above the fifty a second
an eight times replay feeds, and now far enough from any live camera that a
dip does not cross it.

**A channel that was not being listened to kept its sound.** `on_audio`
cleared the waiting samples only while the sink was active; a channel switched
away kept a quarter of a second of sound, and switching back put that old
quarter-second in front of the new one. The other branch clears it too.

**Opening does not fold a whole crowd.** This one is recorded rather than
fixed. The fold ends at the first picture the loop hands over, which at a
hundred and sixty milliseconds of lead is two pictures of a twenty-five frame
stream. A forwarder that flushes more than that leaves the rest spread over the
wire's own timestamps, half a second behind, until the queue stays deep for a
second and `deep_since` folds it back - one visible jump instead of a long lag.
No box here flushes that way: the deepest queue measured was two. The
limitation is written on the `opening` field so the next reader does not take
the name for a promise.

**The sound's delay can still grow.** The waterline is measured against the
queue in this process, not against the samples already inside `AudioTrack`;
nothing reads `getPlaybackHeadPosition`. A camera clock a few parts per million
fast, or a batch of audio after a network repair, can fill the device's buffer
without the waterline ever seeing it, until short writes become holes and the
picture and the sound are no longer together. Fixing it means teaching
`AudioOutput` to report what the device still has queued and skipping a whole
packet when it is over the mark - three implementations and the JNI bridge,
left here as the next piece of work. Related, and also left: the two second
buffer was chosen because a 128 millisecond packet would not fit in six
hundred samples, which was never true - the old expression already asked for
half a second. The real fault was metering sound out twenty milliseconds at a
time, which is fixed. The two seconds can stay as room for a burst, but it is
not the fix it was said to be. And `tanh` at a gain of two is a limiter over
the whole range: a half-scale sample comes out two and a half decibels below
where a plain multiply would put it, while full scale is slightly attenuated.
It prevents wrap-round, which was the point, but it is not "gain plus soft
clipping" and should not be described as such.

The workspace ran 795 tests green, and two builds were put on all four boxes.
The onn box went offline while they were being checked and came back; its
thirty-two bit package was installed and opened without complaint.

Version to 2.2.102. No changelog, tag or push yet.

## 73. Two attempts at the sound's delay, and why neither is here

The sound still sits two to four seconds behind the picture on the onn box,
and two fixes were tried and taken back out. Both are recorded so neither is
attempted a third time without the measurements in front of it.

**Reading the playback head.** Teach `AudioOutput` to report what the device
has queued and stop writing when it exceeds the watermark. It cannot work: an
`AudioTrack` in `MODE_STREAM` underruns when its writer stops, the head freezes,
and the feedback reads a permanently full track and stops for good. A probe
found the track playing with its queue counter pinned while the queue on this
side grew; the head advanced normally once writing resumed. The policy, not the
device, was wrong. A shorter buffer of three quarters of a second did help - it
cut the measured device backlog from two seconds to four hundred and nine
hundred milliseconds - and that change stands.

**Putting sound on its own clock.** Decode each AAC access unit separately,
stamp it with its RTP timestamp, hold it until that moment, and hand it over
from the packet loop. Three measurements say this is not the fix:
units were placed only three hundred to six hundred milliseconds into the
future, they were handed over within ten milliseconds of their moment, and the
device's own backlog did not shrink. Worse, the access units do not decode to a
fixed length - measured sizes ran from six hundred and forty to fourteen hundred
and fifty-nine samples - so the fixed one-thousand-and-twenty-four-tick spacing
assumed for them was wrong, and the queue grew to eight or twelve units. The
viewer heard a *longer* delay than before. The change was reverted.

**What the measurements do say.** The delay is not in the queue on this side,
nor in when the loop hands sound to the sink: both were measured and small. It
lives below the JNI bridge - in `AudioTrack`'s own buffer and the Amlogic HAL,
whose reported `getTimestamp().framePosition` appears not to be the speaker's
real position, so the depth read here understates what the ear hears. There is
no RTCP sender report from the forwarder either (probed: not one packet on
either track), so there is no NTP-to-RTP mapping to align the two streams by.
A real fix has to measure the speaker's actual position, or give the audio a
clock the sink can follow, neither of which this forwarder offers today.

The forwarder's opening burst remains the source of the first couple of
seconds: video folds it, audio does not. That is still worth doing, but it is a
smaller change than either of the above and should be measured against the
ear, not against `AudioTrack`'s counters.

## 74. Sound without a waterline

Three attempts to make the sound sit closer to the picture were made and
removed (§73). The viewer then supplied the measurement that was missing all
along: the picture itself is about a second behind real life because the
forwarder buffers it, and the sound is only about a second behind the picture -
and the 2.2.98 build, which sounded closer, had no audio waterline at all.

A diff against that build found the difference. Before the live clock work a
decoded audio packet went straight to the sink:

    decode -> output.push(&pcm)

with a half-second AudioTrack buffer. The live clock added a waterline of
`lead + AUDIO_SETTLE` - a hundred and sixty plus a hundred milliseconds - held
the decoded samples until they were past it, and wrote only what was over. The
sink buffer grew from half a second to three quarters. Those two changes are
about half a second of extra delay, on a stream where the picture's own second
comes from the forwarder and cannot be removed here: the sound was being made
to wait for a picture that was already late.

Both are now back to their earlier values: decoded sound is written as it is
decoded, and the track is half a second. The queue and rate fields stay: they
are what a sink reopen drops, so switching channels cannot put the previous
channel's sound in front of the new one. The playback-head log stays too - it
is the only window into the sink's own backlog.

What remains is the forwarder's second, common to both streams, and whatever
the Amlogic HAL adds below the head reading. An RTCP sender report would tie
the two streams to one clock, but the forwarder sends no RTCP at all (§73).
The viewer is the judge of whether this is closer; the counters here cannot
see the speaker.

## 75. The delay is in the recordings and the devices, not the player

The viewer compared the same recording across three Android devices and a
browser, all on the current build:

- onn (Amlogic), SHIELD (NVIDIA) and the Huawei GRL-AL10 (Kirin) each show the
  sound about a second behind the picture.
- Frigate's own WebUI, which is a browser's plain video element and shares no
  code with this player, shows the same thing, a little shorter.

Three different SoCs and an independent player all land in the same place. The
one second is therefore not the player's waterline, its clock, or its handover:
none of those are shared with a browser, and four earlier attempts to fix the
delay here were measured and removed (§73, §74). It is what the recording
carries and what an Android device takes to get sound out of an AudioTrack and
through its HAL - on onn the track is four thousand frames at eight kilohertz
(half a second) and the HAL reports another hundred and fifty milliseconds.

Section 74 is the right state to leave the player in: sound is written as it is
decoded, and the device buffer is half a second, the smallest of the settings
tried. Any further alignment has to come from the forwarder or the recording,
not from here.

## 76. Nine pictures at once, and the eight that were never seen

*Landed 2026-11-23, in 2.3.49.*

A Galaxy S23 FE played the front doorbell's recording with a jump forward about
once a second: the picture stood still, then moved on. The same recording was
smooth on an HK1RBOX (Amlogic), on the NVR and on a desktop, and so was the same
doorbell's live picture on the same phone, in the grid and magnified. The second
camera's recording on the same phone was smooth too.

**Every counter said the stream was fine.** Twenty pictures a second arrived,
decoded and were counted; `late` stayed at zero, so the pacer dropped nothing;
`reordered` stayed at zero, so no B-frames were being put back in order; the
display ran at a fixed sixty hertz; turning the audio off changed nothing.

**What the codec was doing.** Timed per picture on that phone, the live main
stream spent 2-3 ms inside the decode call and the recording spent 12-28. The
live path came back with a picture every time; the recording's came back nine at
a time, the whole output queue released together. The decoder had been asked for
low latency and had accepted it - the key is ignored below API 30, this phone is
API 34, so it was applied - and then did not honour it. A surface shows the
newest picture it is given, so eight of those nine were rendered into the same
refresh and never seen at all. The recording arrived evenly; the picture did
not.

**Why only the recording.** The doorbell's parameter sets carry no VUI, which
leaves a hardware decoder to its own reorder depth (§12, §14). A live session can
put that right: `BaselineFix::new_live` adds `max_num_reorder_frames = 0`, and a
stream that turns out to reorder has the declaration taken back and its decoder
reopened on the set the camera sends. A recording cannot. Its parameter sets
arrive once, in the init segment, and every sample after carries none - a decoder
reopened there would have nothing to configure from, and a wrong declaration
could never be taken back. It gets the baseline constraint flag and nothing else
(`pipeline/shared.rs`). The second camera carries a VUI of its own, which is why
it never batched; the Amlogic boxes honour the low-latency request and hand over
one picture at a time, which is why they were smooth; and the desktop never takes
this path at all, since it decodes through libavcodec and has no surface to fill.

**The fix is in the reading, not the declaring.** `drain_inner` took every output
buffer the codec had ready. It now takes one per call when the session renders
into a surface and is not being thinned: the rest stay decoded, in order, for the
calls that follow, so the handovers come one per frame interval rather than nine
in one refresh. A replay faster than the display follows (`Handover::thinned`)
still takes the whole queue, because the pictures in between are ones nobody
asked to see. `flush` takes all of them - what is left in a codec at the end of a
session is not going to be waited for.

Measured on the same phone: the decode call fell from 28 ms to 5-6 ms a picture,
the burst disappeared, screen-capture differencing showed seven freezes of 200 ms
or more become none, the longest gap between two changed pictures fell from
390 ms to 147 ms, and picture updates rose from 15.9 to 23.7 a second.

**What it costs.** The picture now runs a queue-depth behind the decoder: eight
frames, about four hundred milliseconds at twenty a second. A recording is not
watched against a clock, so nothing waits on it, and it moves the picture closer
to the sound, which is about half a second late on its own (§75). A live decoder
hands over one picture at a time already, so no live picture gains a delay here.
The trade is worth knowing rather than discovering: if the sound is ever given a
shorter buffer, the picture will then be the one that is late.

## 77. A screen with no clock of its own

The doorbell's live picture stuttered - a small hesitation every second or so -
on every platform at once: Windows, the two Linux boxes, three phones. The same
stream in VLC was smooth. The other nine cameras on the same walls were smooth.
A replay of the same camera was smooth, after §76. That combination is what
ruled out almost everything the first look suspected.

**What it was not.** `decoded` equalled `units` and `dropped` was zero, window
after window: no picture was lost in assembly, none in decoding, and the slowest
decode was 1 ms. `timeBeginPeriod(1)` did make the pacer's sleeps land where they
were asked to (50 ms became 51.6 ms of p95 jitter, down from 61.9 ms on the
15.6 ms system tick) and made no difference to the stutter, which ruled out the
timer's resolution as the cause. Three platforms, three decoder backends, three
compositors - and one symptom.

**What the wire does.** ffmpeg, reading the same RTSP address over TCP, printed
the wall-clock moment of every picture: the gaps ran from 3 ms to 229 ms around a
mean of 50. Pictures arrive in batches - two or three inside five milliseconds,
then a hundred, then two hundred - because that is how the forwarder and the
camera's own packets pace a five-megapixel frame. Every other camera here is
1080p at 51.7 a second, where the same batching is 19 ms between pictures and
never shows.

**Two clocks, both the wrong one.**

*The magnified picture.* `LivePacer` places pictures on a clock built from their
own timestamps and hands them over when their moment comes, which is the right
design; its lead was 40 ms and its ceiling 160 ms, three pictures. A batch's
inter-arrival gap is often longer than three pictures, so the queue emptied about
once a second. Measured: handover spacing 37 to 61 ms around a mean of 49, and
one picture in ten stayed up 60 to 140 ms - the stutter, with every counter
insisting the pacing was exact. Raising only the ceiling to 400 ms and letting
the existing feedback find its own depth settled the same stream at 253-283 ms
within eight seconds, after which the spacing measured 48 to 51 with fewer than
one picture in a hundred out of step. `LIVE_LEAD` stays 40: a stream that never
strains never pays, and the doorbell pays what its batches cost.

*The wall.* A grid of more than four tiles is painted on `LIVE_REPAINT`, 40 ms.
The doorbell's sub-stream is 15 a second - 66.7 ms a picture - and 40 is not a
divisor of 66.7, so each picture stayed up for two of those waits or for three by
turns: 50 ms, then 75, then 50. The neighbouring tile, 51.7 a second, showed
50 ms and 50 ms and 50 ms, because it has pictures to spare. Painting the wall on
the stream's clock instead (`FRAME_PACED_TILES` 4 to 10) put every doorbell
picture up for 66 or 67 ms, and cost the N5095 with ten cameras a third of a core:
71% of one core on the timer, 101% on the waker.

**And then it was put back.** Watched on the real wall rather than measured, ten
small tiles showed no difference the eye could find, at three times the cost. What
a magnified picture shows is a step of one picture in a large frame; a tile a
tenth of the screen tall, with the same step, reads as continuous. Four is the
number again, and the wall is painted on the timer; only the magnified picture and
the replay are painted every refresh (§78). The argument for ten was arithmetic
that was right and a conclusion that mattered less than it looked.

**Why VLC is smooth.** It has a video output thread of its own and about a second
of buffer, and it presents on a clock it owns, so the wire's batching is absorbed
before anything is drawn. Nothing in that path is the UI's frame loop. What this
program had was a picture that arrived in batches, a queue three pictures deep,
and a repaint asked for by a 40 ms timer - three independent rates, none of them
the stream's.

**The cost, stated plainly.** A doorbell now runs 250 to 300 ms behind the wire
where it ran 40 to 160; the viewer accepted that, and it is still a quarter of
what VLC costs. Neither change touches a stream that does not strain: a wall of
fast cameras keeps its 40 ms lead and its timer.

## 78. The present that came between two refreshes

Section 77 fixed the two rates the program owned - the pacer's lead and the
wall's timer - and the doorbell still stuttered. What was left was not a counter
the program kept. `units` equalled `decoded`, `dropped` was zero, the handover
spacing read 48 to 51 around 49, the timestamps straight off the wire were 50.0 ms
apart in 596 of 601 intervals, and a picture waited 0.3 ms in the store before a
repaint took it. Every number the process could report said the picture was
arriving on time and being picked up on time.

**Measuring the screen itself.** The only thing left to measure was the screen,
so this section is the first here measured that way: ten seconds recorded with
Desktop Duplication at 59 a second, lossless, then every pair of consecutive
frames compared pixel by pixel. A picture that has not changed compares as
exactly zero - no compression, no colour conversion - so the moments the screen
actually changed are a precise answer and owe nothing to a counter. One way of
capturing had to be thrown out first: GDI (`gdigrab`) reported 167 changes where
Desktop Duplication showed 155, and capping at 4K it could not reach 60 a second
at all.

**What the screen did.** Ten seconds of the doorbell's main stream, twenty
pictures a second, two hundred changes owed:

| asked for a repaint | changes | 50 ms | 100 ms | p90 |
|---|---|---|---|---|
| when a picture landed (the timer and the waker) | 155 | 53 | 23 | 100 ms |
| every refresh | 193 | 114 | 19 | 67 ms |

Twenty-three times in ten seconds a picture stayed up for a whole extra refresh.
The content was never late and never dropped - the present was. A picture handed
over at an arbitrary instant is shown at the next refresh, and whether that is six
refreshes away or seven is a coin toss; asking for a repaint as soon as the frame
before it is finished puts every present on a refresh boundary, so a picture up
for six refreshes is up for exactly six.

**The batches inside the process.** One more source of the same shape was in the
handover itself. `hand_over_due` used to hand over every picture whose moment had
come, `while` there was one; five megapixels cost 6.5 ms to decode and copy back,
so a wire batch of four arriving during that left two or three due at once, and
they went out six milliseconds apart and were published six milliseconds apart -
a burst and a wait, on a stream whose timestamps are fifty milliseconds apart to
the tenth. `xgview::video`'s own `picture rhythm` showed it: half the three-second
windows read `50 (33-91)` before, `49 (47-52)` after handing over one per pass.

The handover needs the timer to be fine as well as the lead to be deep. Asked
for at the system's 15.6 ms period, the interval between two handovers measured
36 to 63 ms; with `timeBeginPeriod(1)` at start-up it measured 48 to 51. That
one was in §77 already and looked like it had done nothing, because the stutter
it was meant to cure was being made by the present, not by the clock - but
removing it now takes the handover back to 36 to 63, so it stays.

**What is left, and where it comes from.** 193 of 200 is not 200: about one
picture in fifty still stays up 66.7 ms instead of 50, and a viewer watching for
it can see that. The cause is not the wire, the decoder or the timer. Measured
inside the app, the gap between two repaints has a median of 23 ms while no
frame's own work reaches 6 ms - `XGVIEW_FRAME_MS=6` for forty-five seconds wrote
not one line. The frame loop therefore runs on a 23 ms grid that belongs to
eframe, and a picture handed over every fifty milliseconds is rounded to two of
those steps or to three, 46 ms then 69, however exactly it was placed.

Taking the grid away was tried. `PresentMode::Immediate` with Direct3D 12 as the
backend put seventy per cent of the recorded gaps at 50 ms against fifty-four per
cent for the shipped configuration, and was left out anyway: it trades a present
that waits for one that does not, and on Vulkan that present tore - only
twenty-eight per cent of recorded frames were identical to the one before them,
against sixty-five per cent on DXGI - so it would also have meant a new backend
for a Windows-only gain. What would remove the grid is taking the picture out of
egui's frame loop entirely and presenting it on a surface of its own, the way the
Android build already does with a `SurfaceView`. That is a structural change, and
this section is where it is recorded as the next step rather than done here.

**The cost, and what it is not paid for.** A ten camera wall repainting every
refresh measured 110% of one core on the N5095 (four cores), against 101% driven by
the waker and 71% by the timer. Watched on the wall, the difference between the
last two was not visible - a tile is too small for a step of one picture to show -
so the wall went back to its timer (§77) and keeps 71%. Only the magnified picture
and the replay repaint every refresh; one large picture is the cheapest thing
there is to composite, and the magnified view measured 27% of one core for the
whole of it - decode, upload, composition and present - against a stream that
costs 6.5 ms a picture to decode. The wall, having gone back to its timer, pays
nothing at all.

## 79. The lead that was spent on the first picture

*Landed 2026-11-23, in 2.3.51.*

The front doorbell's live picture stuttered and its recording did not. Every
counter on the pacing said the stream was fine: twenty pictures a second
arrived, the frame interval was forty-nine to fifty, and the handover mean was
forty-nine. The stutter was there on every platform and only on that camera.

**A recording was never the reference it looked like.** A recording is played
against a clock and from a buffer: `recording_session` reads seconds of pictures
at a time and places each at `began + played`, sleeping until its moment comes
and giving a picture up only when it is a quarter of a second past its own. The
arrival of a byte has nothing to do with when a picture is shown. A live session
has no such freedom - it shows what it has, and its clock can only be as good as
the lead between the moment a picture is due and the moment it is in hand. So
the recording proves the stream, the decoder (6.5 ms a picture) and the whole
drawing path are sound, and says nothing at all about the wire's rhythm. That
was the only variable left.

**The lead was doing nothing.** Measured with `XGVIEW_LIVE_LEAD_MS=400` pinned
(the switch added for this), `lead_ms` read 400 and the queue read `held=0`,
`deepest=1`, with `late_handed` gaining a picture a window - every handover was
one the clock had reached after its own moment. Two things spent the lead:

- `reanchor` set the anchor's wall clock to `now - lead`, which puts the anchor
  picture's moment *at* now rather than a lead after it. That is right for a
  clock being thrown at the present and wrong as a state to stay in: the lead is
  not re-applied afterwards, so one re-anchor leaves the lead at zero for the
  rest of the session. The opening re-anchored on every picture of a crowd, so
  the session began at zero buffer and never left it.
- The crowd rule read *depth* as backlog: a queue still deeper than five
  pictures a second after it formed was folded to its newest member. A lead of
  four hundred milliseconds holds eight pictures of a twenty-a-second stream,
  so a working buffer was folded away once a second - the buffer and the rule
  were fighting, and the rule won.

**What was changed.**

- `reanchor` anchors at `now`. A picture that is two seconds late is still
  shown now, because its moment is in the past either way, and the pictures
  after it queue into the lead instead of into nothing.
- The crowd rule asks what the past looks like rather than how deep the queue
  is: a queue deeper than a batch *and* a picture in front a second past its own
  moment. Depth alone is what a buffer is, and a live camera's batch gaps are
  what it is for.
- The opening no longer re-anchors on every arrival; a short crowd keeps its own
  timestamps and plays out one per frame, which is the stream catching up at its
  own speed rather than a jump.

**Measured.** With the lead pinned at 400 ms: `held=8`, `deepest=9`,
`gave_up=0`, `folded=0`, `moved_clock=0`, and the handover gaps 47-52 ms where
they had been 0 to 223. Left to learn on its own the lead settled at 154 ms and
the same figures held. Eight seconds of the screen captured at sixty a second
(`ddagrab`, passthrough, frame hashes): 202 changes, not one gap over 80 ms, the
longest 67 ms - one refresh short of four frames at 60 Hz, and no double
changes. The same screen before the change had gaps of 100 and 220 ms.

**What the switch is for.** `XGVIEW_LIVE_LEAD_MS` fixes the lead and stops
`retune` in both directions. It answers "does this stream play smoothly with
this much buffer"; it is not a setting, and nothing sets it in normal use.
`lead_ms`, `anchor_age_ms`, `front_wait_ms` and `resets` in the window log are
what the diagnosis was made from and are cheap enough to keep.

**What the figures are.** The queue settles at about `lead / interval`: two or
three pictures at a hundred and fifty milliseconds of a forty-nine millisecond
stream, eight at four hundred. A window read while the lead is being narrowed
shows more than that, because a narrowing moves the moments of the pictures
already queued and not the pictures themselves; the depth settles over the
following second or two.

## 80. The camera that prints its own time

A live tile's corner used to read the client's own clock. That agrees with the
picture only while the client sits in the same zone as the device: take it to
another one and the number in the corner and the number burned into the picture
differ by a fixed number of hours, with no way to tell which is right.

**Why not ask for a timezone.** ONVIF offers `GetSystemDateAndTime`, whose reply
carries a `TZ` string and a UTC time alongside the local one. Neither can be
trusted on the cameras in the field: the UTC fields run an hour behind in
winter, and the `TZ` strings carry daylight-saving rules that do not hold. The
local fields are the only ones that match the picture. They are six numbers,
not a zone, so they are treated as six numbers.

**What is stored.** Once at start and every half hour after, one SOAP call per
ONVIF camera reads those fields and keeps the difference between them (read as
UTC) and the client's UTC at the midpoint of the exchange. Drawing the corner
adds that difference to the client's UTC now. The client's local timezone is
never read, so travelling with the client cannot move the corner. The last
answer is kept when a refresh fails: blanking the corner or dropping back to
the client's zone would be a worse failure than a clock an hour or two old.

**What the difference can and cannot follow.** It is a number of seconds on a
UTC clock, so a day, a month or a year turning over needs nothing from it: the
client's UTC carries the carry, and the six fields are read through the civil
calendar on the way in. A leap day is accepted or refused by the calendar in
the same way. Daylight saving is the one thing it does not follow. The device
jumps its own wall clock by an hour at the switch; the difference was measured
before that and stays fixed, so the corner reads an hour wrong until the next
refresh puts the new difference in. That window is at most the refresh period.
It is not worth a SOAP call per frame to close, and on these cameras the
reported daylight-saving rules are wrong anyway. A client that travels carries
no zone of its own into any of this: UTC is the same everywhere.

**What is left alone.** Frigate cameras already use the recorder's zone from
`ui.timezone`, and recordings are placed by their timestamp in that zone; both
paths are unchanged. Direct cameras that are not ONVIF have no service to ask
and keep the client's clock. The blackout schedule is the viewer's own, and
stays in the viewer's own zone.
