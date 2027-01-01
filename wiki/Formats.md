| | |
|---|---|
| Opens, makes and changes | 7z, ZIP, TAR |
| Opens and makes | TAR.GZ, TAR.BZ2, TAR.XZ, GZ, BZ2, XZ |
| Opens | RAR (old and new, with passwords, in parts), Zstandard, LZMA, LZIP, LZ4, Brotli, Z, CAB, LZH, ARJ, CPIO, AR, DEB, RPM, Intel HEX |
| Mac packages | PKG, XIP and XAR, down to the files in their Payload |
| Discs and disk images | ISO, UDF, DMG, sparse images of macOS and Android, IMG, VHD, VHDX, VMDK, VDI, QCOW2 |
| File systems on them | NTFS, FAT, exFAT, ext2/3/4, HFS+, APFS, SquashFS, CramFS |
| Windows files | WIM, CHM, MSI installers, NSIS installers |

Files that are ZIP archives under another name open too, like JAR, APK, EPUB and DOCX.

Installers run on a double-click, and Office files open in their own program. To look inside one, right-click it and pick **Look inside as an archive**.

**Not supported**

- Encrypted disks and disk images
- ESD and other WIM files packed with LZMS
- Disks that only hold the changes to another disk
- Files compressed by NTFS, classic HFS, LVM
- Inno Setup installers, and NSIS installers with BZIP2
- UEFI firmware, and the sections inside programs
