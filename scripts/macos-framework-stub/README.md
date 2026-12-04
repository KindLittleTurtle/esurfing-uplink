# CoreFoundation stub for cross-linking macOS binaries

Rust's standard library asks the linker for `-framework CoreFoundation` on
macOS: it reads the system time zone through `CFTimeZone*` and releases
strings through `CFRelease`.

A macOS build normally finds the real framework in the SDK. A cross build from
Linux or Windows has no SDK, and zig only ships `libSystem.tbd` - the
CoreFoundation framework is part of macOS itself, not of the C library that zig
carries. Without it the link stops with:

```
error: unable to find system framework "CoreFoundation". searched paths: none
```

The `.tbd` file in this directory is the smallest possible stand-in: it names
the framework's real install path and lists the seven symbols the standard
library uses. Linking against it records an ordinary `LC_LOAD_DYLIB` entry for
`/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation`,
which is exactly the library every macOS machine has, so the binary binds to the
system framework at runtime. Nothing is bundled and nothing is stubbed at run
time: only the link-time description is supplied.

`scripts/package.sh` passes this directory with

```
RUSTFLAGS="-C link-arg=-F<scripts/macos-framework-stub/System/Library/Frameworks"
```

If a future Rust release needs another CoreFoundation symbol, the link fails
with `undefined symbol: _CF...`; add that symbol to the list above. Do not
replace the list with `-Wl,-undefined,dynamic_lookup`: that hides genuinely
missing symbols and moves the failure to run time.