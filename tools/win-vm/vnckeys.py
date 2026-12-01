#!/usr/bin/env python3
"""Minimal VNC client: sends key presses to the VM (VMware VNC, no auth, localhost).
Usage: vnckeys.py <port> key [key ...]   keys: down up enter space tab esc f8 or text:abc, sleep:0.5"""
import socket, struct, sys, time
KS = {"down":0xff54,"up":0xff52,"left":0xff51,"right":0xff53,"enter":0xff0d,"space":0x20,"tab":0xff09,"esc":0xff1b,"f8":0xffc5,"f10":0xffc7,"shift":0xffe1,"win":0xffeb,"ctrl":0xffe3,"alt":0xffe9,"bksp":0xff08}
port = int(sys.argv[1]); s = socket.create_connection(("127.0.0.1", port), timeout=10)
ver = s.recv(12); s.sendall(b"RFB 003.008\n")
n = s.recv(1)[0]; types = s.recv(n)
if 1 not in types: sys.exit("no None auth: %r" % types)
s.sendall(b"\x01"); res = s.recv(4)
if res != b"\0\0\0\0": sys.exit("auth failed")
s.sendall(b"\x01")  # shared
hdr = s.recv(24); name_len = struct.unpack(">I", hdr[20:24])[0]; s.recv(name_len)
def key(sym):
    s.sendall(struct.pack(">BBHI", 4, 1, 0, sym)); time.sleep(0.05)
    s.sendall(struct.pack(">BBHI", 4, 0, 0, sym)); time.sleep(0.15)
SHIFTED = dict(zip("~!@#$%^&*()_+{}|:\"<>?", "`1234567890-=[]\\;',./"))
def typechar(ch):
    base = ch.lower() if ch.isalpha() and ch.isupper() else SHIFTED.get(ch)
    if base is None:
        key(ord(ch)); return
    s.sendall(struct.pack(">BBHI", 4, 1, 0, KS["shift"])); time.sleep(0.03)
    key(ord(base))
    s.sendall(struct.pack(">BBHI", 4, 0, 0, KS["shift"])); time.sleep(0.03)
for k in sys.argv[2:]:
    if k.startswith("sleep:"): time.sleep(float(k[6:]))
    elif k.startswith("text:"):
        for ch in k[5:]: typechar(ch)
    elif "+" in k and len(k) > 1:
        parts = k.split("+")
        for m in parts[:-1]: s.sendall(struct.pack(">BBHI", 4, 1, 0, KS[m])); time.sleep(0.05)
        last = parts[-1]; sym = KS.get(last, ord(last) if len(last) == 1 else 0)
        key(sym)
        for m in reversed(parts[:-1]): s.sendall(struct.pack(">BBHI", 4, 0, 0, KS[m])); time.sleep(0.05)
    else: key(KS[k])
s.close()
