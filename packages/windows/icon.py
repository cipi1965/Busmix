#!/usr/bin/env python3
"""Makes a Windows icon of pictures: icon.py <out.ico> <png>..."""

import pathlib
import struct
import sys

pictures = [pathlib.Path(p).read_bytes() for p in sys.argv[2:]]
place = 6 + 16 * len(pictures)
head = struct.pack("<3H", 0, 1, len(pictures))
for data in pictures:
    width, height = struct.unpack(">2I", data[16:24])
    # 256 is written as 0
    head += struct.pack("<4B2H2I", width % 256, height % 256, 0, 0, 1, 32, len(data), place)
    place += len(data)
pathlib.Path(sys.argv[1]).write_bytes(head + b"".join(pictures))
