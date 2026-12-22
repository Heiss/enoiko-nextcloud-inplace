#!/usr/bin/env python3
"""Build src/inplace/photos/cities.gz, the place names for photos.

Input: GeoNames' cities1000.zip (or .txt), or the file cities.json of the npm
package of that name, which republishes the same table every month:

    python3 inplace/tools/cities.py cities1000.zip

The data is GeoNames' (https://www.geonames.org), licence CC BY 4.0.

Output, gzipped: the number of cities (u32), their latitudes and longitudes
in 1/100000 degree (i32 each), then their names, one per line. Little endian.
"""

import gzip
import json
import struct
import sys
import zipfile
from pathlib import Path

OUT = Path(__file__).resolve().parents[2] / "src/inplace/photos/cities.gz"


def read(path):
    if path.endswith(".json"):
        for c in json.loads(Path(path).read_text("utf-8")):
            yield c["name"], c["lat"], c["lng"]
        return
    if path.endswith(".zip"):
        text = zipfile.ZipFile(path).read("cities1000.txt").decode("utf-8")
    else:
        text = Path(path).read_text("utf-8")
    for line in text.split("\n"):
        if line:
            f = line.split("\t")
            yield f[1], f[4], f[5]


def main():
    cities = {(round(float(lat) * 1e5), round(float(lon) * 1e5), " ".join(name.split()))
              for name, lat, lon in read(sys.argv[1])}
    cities = sorted(c for c in cities if c[2])
    n = len(cities)
    raw = struct.pack("<I", n)
    raw += struct.pack(f"<{n}i", *(c[0] for c in cities))
    raw += struct.pack(f"<{n}i", *(c[1] for c in cities))
    raw += "\n".join(c[2] for c in cities).encode("utf-8")
    OUT.write_bytes(gzip.compress(raw, 9, mtime=0))
    print(f"{n} cities, {OUT.stat().st_size} bytes")


if __name__ == "__main__":
    main()
