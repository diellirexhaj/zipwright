libdeflate 1.27 by Eric Biggers and others, MIT (see libdeflate/COPYING), without the parts for gzip, zlib and checksums.

One change, in `lib/deflate_compress.c`: `zipwright_deflate_compress_open` compresses a piece of a longer stream.
Search for "Zipwright" and `leave_open`.
