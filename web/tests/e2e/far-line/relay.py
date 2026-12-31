"""Every connection to port 9000 goes on to the server given. It keeps nothing: what the browser doesn't take, waits on the line."""
import socket, sys, threading


def one_way(a, b):
    try:
        while data := a.recv(65536):
            b.sendall(data)
        b.shutdown(socket.SHUT_WR)
    except OSError:
        for each in (a, b):
            try:
                each.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


def serve(near):
    try:
        far = socket.create_connection((sys.argv[1], int(sys.argv[2])))
    except OSError:
        near.close()
        return
    for each in (near, far):
        each.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    back = threading.Thread(target=one_way, args=(near, far), daemon=True)
    back.start()
    one_way(far, near)
    back.join()
    near.close()
    far.close()


door = socket.create_server(("0.0.0.0", 9000), backlog=64)
print("ready", flush=True)
while True:
    threading.Thread(target=serve, args=(door.accept()[0],), daemon=True).start()
