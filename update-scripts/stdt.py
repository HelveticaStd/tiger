#!/usr/bin/env python3
"""Decode the FMOD string table (STDT chunk) of a .strings.bank and print its paths, sorted.

Usage: stdt.py BANK
"""
import struct
import sys


def decode(path):
    buf = open(path, "rb").read()
    st = buf.index(b"STDT")
    size = struct.unpack_from("<I", buf, st + 4)[0]
    body = buf[st + 8 : st + 8 + size]

    def rec(i):
        o = 8 + i * 8
        return (
            int.from_bytes(body[o : o + 3], "little"),
            body[o + 3],
            int.from_bytes(body[o + 4 : o + 7], "little"),
            body[o + 7],
        )

    a1, c1, _, _ = rec(1)
    pool = body.index(bytes([c1, 0]) + b"ank:/") - a1

    def label(a):
        if a == 0xFFFFFF:
            return ""
        return body[pool + a : body.index(b"\0", pool + a)].decode("utf-8")

    out = []

    def walk(i, prefix):
        a, _, b, n = rec(i)
        s = prefix + label(a)
        if n == 0:
            out.append(s)
            return
        for k in range(n):
            walk(b + k, s)

    sys.setrecursionlimit(10000)
    walk(0, "")
    return sorted(set(out))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    print("\n".join(decode(sys.argv[1])))
