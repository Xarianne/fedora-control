# Handoff note

Written 2026-12-30. Delete this file before merging into `main`.

## Where things stand

Released version: 1.0.0 (`main`, unchanged). The branch `edit-mode` holds three
finished steps, one commit each. None of them is merged or released.

1. **Preview** before installing, removing or running scripts
2. **Search and add** for Fedora packages and Flatpak apps
3. **Edit mode** for tabs, sections and items, with Undo

`preview-changes` and `search-and-add` are local branches at the earlier steps.

## Try it

Close Fedora Control first, or the installed version comes to the front.

    distrobox enter FedoraDev -- cargo build
    ./target/debug/fedora-control

## Next

1. Test a full RPM build in a throwaway container. Not tried yet. New crates:
   `libc`, `serde_json`, `toml_edit`; libadwaita feature is now `v1_7`.
2. Try the real password window and a system-wide Flatpak install. Tests used a
   stand-in for `pkexec` and per-user Flatpaks.
3. Have a different model review what runs as root (`src/dnf.rs`,
   `src/flatpak.rs`, `src/plan.rs`, `src/runner.rs`).
4. Then release: version number, metainfo release notes, merge, tag, COPR.
5. Step 4 of the plan: version locks as a new item kind, using DNF's own
   `versionlock` commands. Not started.

## Decisions to keep

- **Never replay a plan made with `dnf --store`.** It points at downloaded files,
  and replaying those skips signature checks (tested: an unsigned package was
  installed). `dnf.rs` replays a plan of package names only, so DNF downloads and
  verifies them, and refuses if anything differs from the preview.
- **Flatpak has no saved plan.** `flatpak.rs` keeps one process waiting at its own
  "Proceed?" question, and answers it after the user confirms.
- **Unknown output is an error.** A preview that leaves something out is worse
  than none.
- **Config edits move blocks of the original text** (`edit.rs`), then compare the
  result with what was intended before saving. Unusual files are refused.
- **Scripts can't be previewed**, so their text is shown. New ones are only
  written in the config file, since they can run as root.
- **This is a hand-picked list, not an app store.** No ratings, categories or
  updates page, and no bulk import of installed packages, because that would pull
  in what came with the Fedora ISO.

## Testing

    distrobox enter FedoraDev -- cargo test

Set `FEDORA_CONTROL_TEST_CONFIG=/path/to/config.toml` to also try every edit on a
real config. The file is only read.

Test installs and removals only in throwaway containers, never on the real
system. The window was tested in a `fedora:45` container with Xvfb, xdotool and
ImageMagick, using `GDK_BACKEND=x11` and `GSK_RENDERER=cairo`.
