# The tarball is the self-contained bundle that scripts/build-linux.sh
# produces: the executable beside its trimmed FFmpeg and libva libraries,
# linked through an $ORIGIN rpath. The folder has to stay whole - the
# libraries cannot go to %{_libdir} and the executable to %{_bindir} - so the
# bundle is installed into a private directory and only a symlink goes on
# PATH.
#
# There is no build step: this package only wraps the precompiled bundle.
# Version and the first %changelog entry must track [workspace.package] in
# Cargo.toml; scripts/publish-copr.sh refuses to run when Version differs.

%global debug_package %{nil}
# The files are already built and stripped, and their $ORIGIN rpath is the
# design rather than a defect: do not let the distribution's post-processing
# strip, rewrite or reject them.
%global __os_install_post %{nil}

Name:           xgview
Version:        2.4.85
Release:        1%{?dist}
Summary:        A grid viewer for surveillance cameras
License:        MIT
URL:            https://github.com/xhbl/xgview
Source0:        https://github.com/xhbl/xgview/releases/download/xgview-v%{version}/xgview-%{version}-linux-x86_64.tar.gz

# No BuildArch on purpose: COPR's rpkg SRPM step checks BuildArch against the
# builder host and fails with "No compatible architectures found for build".
# The project only builds x86_64 chroots, so the binary RPM gets the correct
# architecture from the build target instead.

# The bundle ships its own FFmpeg (8.0.3) and libva (2.22.0). Declare them
# the way Fedora asks for bundled libraries.
Provides:       bundled(libavcodec) = 8.0.3
Provides:       bundled(libavdevice) = 8.0.3
Provides:       bundled(libavfilter) = 8.0.3
Provides:       bundled(libavformat) = 8.0.3
Provides:       bundled(libavutil) = 8.0.3
Provides:       bundled(libswresample) = 8.0.3
Provides:       bundled(libswscale) = 8.0.3
Provides:       bundled(libva) = 2.22.0

# The bundled libraries sit in a private directory that is not on the default
# loader path, so they must not claim the system sonames: a package that only
# installs xgview must not look like it provides libavcodec to dnf. They are
# still inside this package, where the executable's $ORIGIN rpath finds them -
# and for the same reason their sonames must not be turned into Requires
# either, or rpm would look for them in the distribution's repositories.
%global __provides_exclude_from ^%{_libdir}/xgview/.*$
%global __requires_exclude ^(libav(codec|device|filter|format|util)|libsw(resample|scale)|libva(-drm)?)\\.so.*$

%description
A grid viewer for RTSP/ONVIF surveillance cameras: it pulls the camera
streams itself, draws them as a wall of tiles, and shows the magnified
camera's sound. Built for unattended kiosk screens and remote-first use.

The package carries its own FFmpeg and libva libraries beside the program in
%{_libdir}/xgview, found through an $ORIGIN rpath; it does not use or replace
the distribution's own FFmpeg packages.

%prep
%setup -q -n xgview-%{version}-linux-x86_64

%build
# Nothing to build: the bundle is precompiled.

%install
mkdir -p %{buildroot}%{_libdir}/xgview
install -m 0755 xgview %{buildroot}%{_libdir}/xgview/
cp -a *.so* %{buildroot}%{_libdir}/xgview/
cp -a langs %{buildroot}%{_libdir}/xgview/

# A symlink, not a wrapper: the loader takes $ORIGIN from the real file it is
# running (/proc/self/exe), so a link resolves the libraries beside the target
# as well.
mkdir -p %{buildroot}%{_bindir}
ln -s %{_libdir}/xgview/xgview %{buildroot}%{_bindir}/xgview

install -d %{buildroot}%{_datadir}/applications
# Keep this entry identical to packaging/linux/xgview.desktop, which the deb
# package installs; it is written here rather than taken from a Source file so
# a COPR SCM checkout needs nothing beyond the spec and the release tarball.
cat > %{buildroot}%{_datadir}/applications/xgview.desktop <<'EOF'
[Desktop Entry]
Type=Application
Name=XGView
Comment=A grid viewer for surveillance cameras
Exec=/usr/bin/xgview
Icon=xgview
Terminal=false
Categories=AudioVideo;Video;
StartupWMClass=xgview
EOF
chmod 0644 %{buildroot}%{_datadir}/applications/xgview.desktop

install -d %{buildroot}%{_datadir}/icons/hicolor
cp -a icons/hicolor/. %{buildroot}%{_datadir}/icons/hicolor/

%files
%dir %{_libdir}/xgview
%{_libdir}/xgview/xgview
%{_libdir}/xgview/*.so*
%{_libdir}/xgview/langs
%{_bindir}/xgview
%{_datadir}/applications/xgview.desktop
%{_datadir}/icons/hicolor/*/apps/xgview.png

%changelog
* Wed Dec 23 2026 XHBL <newxhbl@hotmail.com> - 2.4.85-1
- Pause the streams once every window has been minimized for ten seconds on platforms that report minimization, and tolerate twenty-second recording segments in the recording mark.
* Wed Dec 16 2026 XHBL <newxhbl@hotmail.com> - 2.4.81-1
- Version bump for the next release.
* Tue Dec 15 2026 XHBL <newxhbl@hotmail.com> - 2.4.80-1
- XWayland option for Wayland desktops, remembered maximized windows, the fractional-scaling start-size fix, and the macOS window-memory fix.
* Tue Dec 15 2026 XHBL <newxhbl@hotmail.com> - 2.4.79-1
- Remember whether a window was maximized, alongside its normal rectangle.
* Tue Dec 15 2026 XHBL <newxhbl@hotmail.com> - 2.4.78-1
- Fix the start-up window size on fractional-scaled Wayland desktops.
* Tue Dec 15 2026 XHBL <newxhbl@hotmail.com> - 2.4.77-1
- First release of the packaged Linux bundle and COPR project.
* Tue Dec 15 2026 XHBL <newxhbl@hotmail.com> - 2.4.75-1
- Initial package wrapping the precompiled Linux bundle.
