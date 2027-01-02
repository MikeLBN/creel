# <img src="res/creel.svg" width="40" alt=""> Creel

A file manager for archives on Windows, written in Rust. It opens, makes and changes archives without 7-Zip installed.

![The main window](docs/window.png)

Get `Creel.exe` from the [latest release](https://github.com/MikeLBN/creel/releases/latest). It is one file with no installer. Website: [mikelbn.github.io/creel](https://mikelbn.github.io/creel/). Help: [the wiki](https://github.com/MikeLBN/creel/wiki).

## What it does

- Browses folders and archives in tabs, with search
- Opens network shares: type `\\server` or `\\server\share`, or look under Network. A share that needs a password brings up Windows' own sign-in; Creel never sees the password
- Split view with two folders side by side (F9). Extracting suggests the other side
- Details or thumbnails, chosen at the right of the status bar for each side. Thumbnails work inside archives too
- Drags files between tabs and sides: folder to folder copies (with Shift, moves), out of an archive extracts, into an archive adds. Hold them over a tab to bring it up
- Favorites for folders, shares and archives, by the star, Ctrl+D or dragging them to the left
- Previews text and pictures inside an archive without unpacking them to disk
- Shows speed on a graph, time left, files done and the size so far while it works
- Extracts everything or a selection, by button, copy and paste, or by dragging files out
- Makes 7z, ZIP, TAR, TAR.GZ, TAR.BZ2 and TAR.XZ archives, with passwords for 7z and ZIP, and in pieces
- Changes 7z, ZIP and TAR archives: add, rename, delete, new folder. The new archive is checked before it replaces the old one
- Tests archives and shows checksums
- Optional entries in Explorer's right-click menu, in the menu after dragging with the right button, and under "Open with"
- Command line switches in 7-Zip's style, without ever opening a console window. For terminals and scripts there is `creelc.exe`, which goes next to `Creel.exe`. [All of them](https://github.com/MikeLBN/creel/wiki/Command-line)
- Light and dark, following Windows, and four neutral grays
- Updates itself from this page

Settings are kept in `Creel.ini` next to the program. The registry is only touched when you turn on the right-click menu or "Open with" in Settings, and turning them off removes everything again. The menu after dragging needs `CreelMenu.dll`, which Creel puts next to itself and takes away with the same switch.

## Formats

| | |
|---|---|
| Opens, makes and changes | 7z, ZIP, TAR |
| Opens and makes | TAR.GZ, TAR.BZ2, TAR.XZ |
| Opens | RAR (old and new, with passwords, in parts), GZ, BZ2, XZ, Zstandard, LZMA, LZIP, LZ4, Brotli, Z, CAB, LZH, ARJ, CPIO, AR, DEB, RPM, Intel HEX |
| Mac packages | PKG, XIP and XAR, down to the files in their Payload |
| Discs and disk images | ISO, UDF, DMG, sparse images of macOS and Android, IMG, VHD, VHDX, VMDK, VDI, QCOW2 |
| File systems on them | NTFS, FAT, exFAT, ext2/3/4, HFS+, APFS, SquashFS, CramFS |
| Windows files | WIM, CHM, MSI installers, NSIS installers |

Installers run on a double-click as usual. To open one instead, right-click it and pick "Look inside as an archive". Archives in archives open on a double-click too, and files without an ending are opened by what is in them.

Not supported: encrypted disks and disk images, ESD and other WIM files packed with LZMS, disks that only hold the changes to another disk, files compressed by NTFS, classic HFS, LVM, UEFI firmware, the sections inside programs, NSIS installers with BZIP2, and Inno Setup installers. WIM files can't be made.

## Untrusted archives

File names that would land outside the chosen folder are kept inside it, links become plain copies or are left out, archives that unpack to an absurd size stop with a question, nothing is overwritten without asking, and files from a downloaded archive keep the mark that makes Windows warn about them.

## Disclaimer

This software was made by Claude (an AI), directed by MikeLBN. It is provided as is, without any guarantees or liability. Keep backups of anything that matters.

## Dependencies

| Library | Used for | License |
|---|---|---|
| [sevenz-rust2](https://crates.io/crates/sevenz-rust2) | 7z | Apache-2.0 |
| [lzma-rust2](https://crates.io/crates/lzma-rust2) | XZ, LZMA, LZIP | Apache-2.0 |
| [zip](https://crates.io/crates/zip) | ZIP | MIT |
| [rars](https://crates.io/crates/rars) | RAR | Apache-2.0 |
| [flate2](https://crates.io/crates/flate2) with [zlib-rs](https://crates.io/crates/zlib-rs) | GZIP, Deflate | MIT or Apache-2.0; Zlib |
| [bzip2](https://crates.io/crates/bzip2) with [libbz2-rs-sys](https://crates.io/crates/libbz2-rs-sys) | BZIP2 | MIT or Apache-2.0; bzip2-1.0.6 |
| [ruzstd](https://crates.io/crates/ruzstd) | Zstandard | MIT |
| [lz4_flex](https://crates.io/crates/lz4_flex) | LZ4 | MIT |
| [brotli](https://crates.io/crates/brotli) | Brotli | BSD-3-Clause and MIT |
| [tar](https://crates.io/crates/tar) | TAR | MIT or Apache-2.0 |
| [lzxd](https://crates.io/crates/lzxd) | CAB, CHM | MIT or Apache-2.0 |
| [delharc](https://crates.io/crates/delharc) | LZH, ARJ | MIT or Apache-2.0 |
| [zstd](https://crates.io/crates/zstd) with the [reference library](https://github.com/facebook/zstd) in C | Zstandard inside 7z | MIT; BSD-3-Clause |
| [msi](https://crates.io/crates/msi) | MSI | MIT |
| [ntfs](https://crates.io/crates/ntfs) | NTFS | MIT or Apache-2.0 |
| [ext4-view](https://crates.io/crates/ext4-view) | ext2, ext3, ext4 | MIT or Apache-2.0 |
| [lzfse_rust](https://crates.io/crates/lzfse_rust) | DMG, files compressed by macOS | MIT or Apache-2.0 |
| [crc32fast](https://crates.io/crates/crc32fast), [sha1](https://crates.io/crates/sha1), [sha2](https://crates.io/crates/sha2) | Checksums | MIT or Apache-2.0 |
| [image](https://crates.io/crates/image) | Picture previews | MIT or Apache-2.0 |
| [windows](https://crates.io/crates/windows), windows-sys, windows-core, windows-numerics | Windows itself | MIT or Apache-2.0 |
| [winresource](https://crates.io/crates/winresource) | Icon and version, at build time | MIT |
| [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) | Icons | MIT |

The libraries these bring in are listed in `Cargo.lock`.

## Building

On Windows, with the Rust tools from rustup: `cargo build --release -p creel-menu`, then set `CREEL_MENU` to the full path of `target\release\CreelMenu.dll`, then `cargo build --release`. Without the first two steps, only the menu after dragging is missing.
