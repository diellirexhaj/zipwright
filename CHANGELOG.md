# Changelog

## 0.1.0

First version.

- Unpacks zip files on all cores: Stored, Deflate, Deflate64, Zstandard, ZIP64
- Frees the archive while it is unpacked, on NTFS, ReFS, APFS and most Linux file systems, also inside of one huge file
- Goes on after a stop or a crash
- Packs on all cores into normal zip files. Large files get an index, so that Zipwright can unpack them on all cores too
- Tests archives
- A window with a map of the archive and the use of the disk, and `zipw` for the terminal
