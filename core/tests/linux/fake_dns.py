"""Tiny DNS responder for the Linux scenario test: answers every query with
one (dummy) record so NetPulse's DNS check sees a healthy server."""
import socket, struct, sys

port = int(sys.argv[1]) if len(sys.argv) > 1 else 53
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("127.0.0.1", port))
while True:
    data, addr = s.recvfrom(512)
    if len(data) < 12:
        continue
    flags = struct.pack(">H", 0x8180)
    counts = struct.pack(">HHHH", 1, 1, 0, 0)
    answer = b"\xc0\x0c" + struct.pack(">HHIH", 1, 1, 60, 4) + bytes([10, 0, 0, 1])
    s.sendto(data[:2] + flags + counts + data[12:] + answer, addr)
