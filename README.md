<p align="center"><img src="docs/icon.svg" width="76" alt=""></p>

<h1 align="center">Zipwright</h1>

<p align="center">Unpacks a 30 GB zip without needing 60 GB, and packs many times faster than WinRAR.<br>Opens zip, RAR and 7z. Free, open source, written in Rust.</p>

<p align="center"><a href="#get-it">Get it</a> · <a href="#how-fast">How fast</a> · <a href="#freeing-the-archive">Freeing the archive</a> · <a href="#without-the-window">Without the window</a> · <a href="#what-it-cannot-do">What it cannot do</a></p>

<p align="center">
<img src="docs/freeing.png" width="860" alt="An archive is unpacked. A field of small squares shows which parts of it are already freed. Below, a chart shows archive and files on the disk over time, far below a dashed line for a normal unzip."><br>
<sub>The real program in the middle of its work. Green is what is left of the archive, grey are its files. The dashed line is what a normal unzip would need.</sub>
</p>

Normally the archive stays whole until its last file is out, so for a moment both have to fit on the disk. Zipwright can give back each part of the archive as soon as its files are safe. **Measured: an archive of 7.80 GB with 8.05 GB of files never took more than 8.24 GB together.** A normal unzip needs 15.85 GB for it.

If you want to keep the archive, it does that too, and it is still fast.

## How fast

Seconds, the middle one of three runs, the smaller the better. Ryzen 5 5500 (6 cores), NVMe disk, Windows 11, files already in the memory of Windows.

| Packing | Zipwright fast | Zipwright normal | WinRAR 7.01 fastest | WinRAR 7.01 normal |
| --- | --: | --: | --: | --: |
| The program folder of Blender, 6,734 files, 907 MB | **1.6** (435 MB) | **2.1** (416 MB) | 14.7 (424 MB) | 16.6 (414 MB) |
| One file of 944 MB | **0.8** (433 MB) | **1.1** (433 MB) | 9.1 (433 MB) | 13.4 (438 MB) |

| Unpacking | Zipwright | WinRAR 7.01 | tar of Windows |
| --- | --: | --: | --: |
| The folder of Blender, packed by WinRAR | **9.5** | 14.4 | 14.8 |
| One file of 944 MB, packed by WinRAR | **2.0** | 4.2 | 2.3 |
| One file of 944 MB, packed by Zipwright | **1.2** | 4.4 | 1.9 |

WinRAR was set to make zip files. Its own RAR format can get smaller and was not measured. When many small files are unpacked, Windows itself needs most of the time to create them, so there is less to win, and the times vary a lot from run to run (8.1 to 10.8 seconds for Zipwright in the first line).

*Small*, the slowest setting, makes 405 MB out of the first example in 15 seconds.

**Reading RAR.** The same content as RAR 5 archives made by WinRAR, read and checked completely, without writing:

| Checking | Zipwright | UnRAR 7.01 |
| --- | --: | --: |
| The folder of Blender | **1.2** | 2.8 |
| The same as a solid archive | **1.8** | 2.5 |
| One file of 944 MB | **1.3** | 2.1 |

With writing, the disk decides more than the program does: the first archive took 10 and 13 seconds with Zipwright, 20 and 14 with UnRAR.

## Get it

**Windows:** download [zipwright-windows-x64.zip](https://github.com/diellirexhaj/zipwright/releases/latest/download/zipwright-windows-x64.zip), unpack it and start `zipwright.exe`. Nothing gets installed. `zipw.exe` for the terminal is in it too. The files are not signed, so Windows may show "Windows protected your PC". Choose *More info*, then *Run anyway*.

**Or build it** with [Rust](https://rustup.rs) 1.95 or newer and a C compiler:

```
git clone https://github.com/diellirexhaj/zipwright
cd zipwright
cargo run --release
```

Drop an archive on the window to open it, or files and folders to pack them.

**Instead of WinRAR:** choose *Open archives with Zipwright always…* on the start page, or run `zipwright --register`. That adds Zipwright to the programs that can open zip, RAR and 7z, and puts *Unpack with Zipwright* and *Pack with Zipwright…* into the menu of the right mouse button (on Windows 11 under *Show more options*). It is only for your user and needs no administrator. Then choose Zipwright in the settings of Windows, because no program is allowed to do that step for you. `zipwright --unregister` takes it all back. Leave the program in its folder after that, or register it again.

## Looking into an archive

Walk through the folders as on a disk, or search all of them at once. A double click opens a single file without unpacking the rest. That is a copy, so changes to it do not get into the archive. Pick files with Ctrl and Shift, and unpack only those. Everything also works with the arrow keys, Enter and Backspace.

![An open RAR archive with its folders and files on the left. On the right, the folder for them, and how much space they need.](docs/archive.png)

## Freeing the archive

Choose *Free it meanwhile*. It works with zip files and with RAR 5, the usual format of WinRAR today. **The archive is gone at the end**, that is the point of it. This is the order for every part:

1. The file is written and its checksum compared.
2. The system has to confirm that it is on the disk, not only in memory.
3. That is noted in a small file next to the archive (`name.zip.zipwright`), and the note has to be on the disk as well.
4. Only then the part of the archive is freed.

So whenever it is cut off, open the archive again and it goes on. What is damaged is never freed, and everything else still comes out. With a password, it needs the same one again to go on, and the small file next to the archive does not give it away.

**One huge file inside the archive** is the hard case, because there is nothing finished that could be freed. Archives made by Zipwright have a checksum for every megabyte or so, and are freed in between. For archives of other programs, Zipwright first reads the whole file once to be sure that it is good, and then frees it while writing. That takes longer, but no byte goes before the file is known to be fine.

**RAR** has no place where its reader could just start again. So Zipwright reads all of the archive once and checks it. If anything is damaged, it stays as it is. Then the files are written from the first to the last, and at every point where something is freed, the state of the reader goes into a file next to the archive as well. RAR in parts works too: every part shrinks, and all are gone at the end. The recovery record goes first, because it is of no use any more.

**How much extra space:** about a tenth of the archive, at least 64 MB and at most 4 GB. `--room` changes it. If files are much larger than the archive, they of course need their space at the end. Before it starts, Zipwright says what it needs, and it does not touch anything if that is not there.

It works on NTFS, ReFS, APFS, ext4, XFS and Btrfs, when archive and folder are on the same disk. Not on FAT32 and exFAT, which most USB sticks have. If a snapshot or a shadow copy of the disk still holds the archive, the space only comes back when that is gone.

## Without the window

```
cargo install --git https://github.com/diellirexhaj/zipwright zipwright-cli

zipw unpack game.zip                    # into the folder "game" next to it
zipw unpack game.zip --free             # and free the archive meanwhile. It is gone at the end
zipw unpack game.zip --free --plan      # only say how much space that needs
zipw pack folder -o folder.zip          # --level store, fast, normal or small
zipw list game.zip
zipw test game.zip                      # compare all checksums
zipw unpack films.rar -p secret         # RAR and 7z as well, and with a password
```

It ends with 0 if everything is fine, 1 if some files failed, and 2 if it could not run.

## How it works

- **Small files** are packed whole, many at the same time. **Large files** are cut into pieces of 1 MB or more that are packed independently and put one after the other into a single normal stream. Every zip program can read it. The places of the pieces are in an extra field that others skip, and that is how Zipwright can also *unpack* one large file on all cores.
- The compression is [libdeflate](https://github.com/ebiggers/libdeflate), with a small addition that lets it work on pieces of a stream (`crates/engine/vendor`).
- Freeing means making holes in the file (`FSCTL_SET_ZERO_DATA`, `fallocate`, `F_PUNCHHOLE`). Nothing is copied or moved.
- To stop in the middle of a huge file of another program and go on later, Zipwright notes the place between two deflate blocks, down to the bit.
- For freeing RAR, Zipwright has its own reader (`crates/engine/src/rar5.rs`), which can write down its state between two blocks and go on from there. Everything else of RAR is read by [rars](https://crates.io/crates/rars), and 7z by [sevenz-rust2](https://crates.io/crates/sevenz-rust2), both written in Rust. There is no code of UnRAR in it.

| Crate | What is in it |
| --- | --- |
| `engine` | zip files, packing, unpacking, freeing. No window |
| `cli` | `zipw` |
| `app` | `zipwright`, with [egui](https://github.com/emilk/egui) |

## How it was tested

- **Killed in the middle:** a test ends the program without a warning, starts it again, and repeats that until the archive is unpacked, over 30 times on this computer. Then every byte has to be right. Another one stops it at many points and measures what the disk really holds.
- **RAR archives of WinRAR 7.01** of 350 MB, one huge file, normal, solid with a recovery record, and in parts, were freed and killed again and again in between. Every file was the same afterwards. That was done by hand, a smaller one is in the automatic tests.
- **With other programs:** WinRAR 7.01, .NET, Python, Info-ZIP `unzip` and the tar of Windows unpack its archives, and it unpacks those of WinRAR, .NET, Python and tar.
- **RAR, 7z and passwords:** archives of WinRAR 7.01, normal, solid, in parts, with copies, with a password and with hidden names. Of 114 difficult RAR files from the tests of libarchive, old formats included, Zipwright and UnRAR agree on 111. The other three are damaged on purpose, and Zipwright refuses them.
- **Damaged and evil archives:** 1,500 broken ones in every test run, names that want to leave the folder, files that are there twice, entries that share their data.

**Not tested:** a real power cut. Freeing on ReFS, XFS and Btrfs: NTFS was tried here, ext4 and APFS only by the automatic tests. Deflate64 with a file from Windows Explorer, only with a small one made for the test. Archives over 8 GB. Linux and macOS by hand, only the automatic tests run there. For something that you cannot get again, keep the archive.

## What it cannot do

- **Make RAR or 7z.** It only reads them. RAR may only be made by WinRAR, that is in its licence.
- **Free 7z**, RAR with a password, and the older format RAR 4. They can only be unpacked the normal way.
- **Set a password** when packing. It opens zip files with one, old and AES.
- **Split zip files** (`.z01`, `.zip.001`). RAR in parts works. Tar and others do not.
- **Add to or change** an archive that is there.
- **Bring back an archive that was freed.** Pack the files again if you need it.

If you want to free 7z archives as well, look at [HatchZip](https://github.com/xevrion/hatchzip).

## License

MIT. The font is Inter, under the SIL Open Font License. libdeflate is MIT. The licences of all packages in the programs are in [THIRD-PARTY.md](THIRD-PARTY.md). WinRAR is a trademark of its owner, who has nothing to do with this project.
