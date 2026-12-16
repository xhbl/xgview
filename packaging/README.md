# Packaging metadata

Platform-first, so each platform's native packaging files stay together and a
new format can be added without moving what is already here:

```
packaging/
  linux/
    xgview.desktop      desktop entry shared by every Linux package format
    rpm/xgview.spec     COPR / rpmbuild spec
    deb/control.in      Debian control template
    deb/postinst        package maintainer script
```

The scripts that drive these files live in `scripts/`:

- `scripts/build-linux.sh` builds the self-contained Linux tarball that every
  Linux package wraps;
- `scripts/pack-linux-deb.sh` turns that tarball into the `.deb`;
- `scripts/publish-copr.sh` triggers the COPR build of the spec;
- `scripts/fetch-copr-rpm.sh` downloads the resulting `.rpm`.

Possible future extensions would sit beside them, for example
`packaging/windows/` for an installer definition or `packaging/macos/` for a
bundle template.
