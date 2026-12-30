# Changelog

## 0.2.0

- Frees RAR archives while unpacking: RAR 5 and newer, normal, solid and in parts. All of the archive is checked before the first byte is freed
- Going on after a crash waits when a virus scanner still has the last file open

## 0.1.1

- Zip files with a password can be freed while unpacking, too

## 0.1.0

First version.

- Unpacks zip files on all cores: Stored, Deflate, Deflate64, Zstandard, ZIP64
- Frees the archive while it is unpacked, on NTFS, ReFS, APFS and most Linux file systems, also inside of one huge file
- Goes on after a stop or a crash
- Packs on all cores into normal zip files. Large files get an index, so that Zipwright can unpack them on all cores too
- Opens RAR and 7z, also with passwords and RAR in parts, and zip files with a password
- Folders, a search through all of them, opening and unpacking single files
- Can take the place of WinRAR in Windows: opens archives, and is in the menu of the right mouse button
- Tests archives
- A window with a map of the archive and the use of the disk, and `zipw` for the terminal
