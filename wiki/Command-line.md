Creel takes commands and switches in 7-Zip's style.

```
Creel.exe <command> [switches] <archive> [files...]
```

There are two programs for it:

- **Creel.exe** is for batch files, shortcuts and Task Scheduler. It never opens a console window.
- **creelc.exe** is for terminals and PowerShell. It waits until the work is done, shows progress and can ask. [Download it](https://github.com/MikeLBN/creel/releases/latest/download/creelc.exe) and put it next to `Creel.exe`.

## Commands

| | |
|---|---|
| `a` | Add files to an archive, or make a new one |
| `d` | Delete files from an archive |
| `e` | Extract without folders |
| `l` | List what is in an archive |
| `rn` | Rename in an archive: the old name, then the new one |
| `t` | Test archives |
| `x` | Extract with folders |
| a path | Open it in the window, several as tabs |
| `--menu on`, `--menu off` | Creel in Explorer's menus, like the switch in Settings |
| `--help` | All of this, in short |

## Switches

| | |
|---|---|
| `-o{folder}` | Extract to here, without a space after `-o`. `*` stands for the archive's name |
| `-p{password}` | Password. `-p` alone asks for it |
| `-y` | Yes to every question. Replaces files that are there |
| `-aoa` `-aos` `-aou` | Files that are there: replace, skip, keep both |
| `-x!{name}` | Leave these out. Can be given several times |
| `-r` | When adding, look for the names in subfolders too |
| `-t{type}` | `7z`, `zip`, `tar`, `tgz`, `tbz2`, `txz`, `gzip`, `bzip2`, `xz`. Without it, the name of the archive decides |
| `-mx=0` to `-mx=9` | 0 stores, 1 is fastest, 9 is smallest. 5 is usual |
| `-mm={method}` | `LZMA2`, `LZMA`, `PPMd`, `BZip2`, `Deflate`, `Copy` |
| `-mhe` | Hide the file names too, in a 7z with a password |
| `-ms=off` | Compress every file on its own, in a 7z |
| `-v{size}` | In pieces: `-v100m`, `-v2g` |
| `-slt` | List every detail |
| `-ba` | List only the files, without the lines around them |
| `--window` | Show Creel's progress window, with its questions |
| `--quiet` | Print nothing |
| `-bd` | No progress in the terminal |
| `-sccUTF-8` | Print UTF-8, when the output goes to a file or another program |

Names may have `*` and `?`. In an archive, a name without a folder is looked for everywhere. `@list.txt` reads names from a file, one in each line.

## Examples

Extract into a folder, and replace what is there:

```
Creel.exe x Photos.zip -oD:\Photos -y
```

Every ZIP here, each into a folder of its own name:

```
Creel.exe x *.zip -o*
```

Only the pictures:

```
Creel.exe x Holiday.7z *.jpg *.png -oPictures
```

A backup with a password, hidden names, and no temporary files:

```
Creel.exe a -mx=9 -pSecret -mhe Backup.7z Documents -x!*.tmp
```

In pieces of 100 MB:

```
Creel.exe a -v100m Video.7z Film.mov
```

From a shortcut, with the progress window:

```
Creel.exe x Film.rar -oD:\Films --window
```

Test an archive in a batch file:

```
Creel.exe t Backup.7z -pSecret
if errorlevel 1 echo Something is wrong with the backup
```

The same in PowerShell, which needs creelc:

```
.\creelc t Backup.7z -pSecret
if ($LASTEXITCODE -ne 0) { 'Something is wrong with the backup' }
```

## Files that are there already

In a terminal, creelc asks. When nobody can be asked, **files that are there stay as they are**, and the exit code is 1. Say `-y` or `-aoa` to replace them.

`a` adds to a 7z, ZIP or TAR that is there, and replaces files of the same name in it. Other types can't be added to.

## Exit codes

| | |
|---|---|
| 0 | Fine |
| 1 | Some files were left out |
| 2 | Error, or damage found |
| 7 | Something is wrong with the command line |
| 255 | Canceled |

## Good to know

- A password in a command line can be seen by other programs while it runs, and stays in the history of a terminal. `-p` alone asks for it instead.
- Files named with their folder keep it in the archive, as in 7-Zip: `Docs\a.txt` is stored with `Docs`. With `.\` in front, or a full path, only the last part of the name is stored.
- Ctrl+C stops and tidies up.
