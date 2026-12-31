"""One optional archive round trip for a displayed, idle, leaf Codex thread.
Concatenated with projections.py and inspect.py inside the signed-in worker.
"""


def release_endpoint(path):
    from pathlib import Path
    uid = os.getuid()
    writers = set()
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if proc.stat().st_uid != uid or (proc / "comm").read_text().strip() != "codex":
                continue
            for fd in (proc / "fd").iterdir():
                try:
                    if os.readlink(fd) != path:
                        continue
                    flags = next(line for line in (proc / "fdinfo" / fd.name).read_text().splitlines()
                                 if line.startswith("flags:"))
                    if int(flags.split()[1], 8) & os.O_ACCMODE:
                        writers.add(proc)
                except FileNotFoundError:
                    continue
        except (FileNotFoundError, PermissionError):
            continue
    require(len(writers) == 1, "ReleaseUnavailable")
    proc = writers.pop()
    args = (proc / "cmdline").read_bytes().split(b"\0")
    require(b"app-server" in args and b"--listen" in args, "ReleaseUnavailable")
    listen = args[args.index(b"--listen") + 1]
    require(listen.startswith(b"unix://"), "ReleaseUnavailable")
    sockets = set()
    for fd in (proc / "fd").iterdir():
        try:
            link = os.readlink(fd)
            if link.startswith("socket:["):
                sockets.add(link[8:-1])
        except FileNotFoundError:
            continue
    names = [row[7] for row in map(str.split, (proc / "net/unix").read_text().splitlines())
             if len(row) == 8 and row[6] in sockets and row[3] == "00010000"
             and row[7].startswith(f"/tmp/codex-daemon-{uid}/")]
    require(len(names) == 1, "ReleaseUnavailable")
    sock = Path(names[0])
    require(sock.resolve() == sock and sock.is_socket()
            and sock.stat().st_uid == sock.parent.stat().st_uid == uid
            and not sock.parent.stat().st_mode & 0o022
            and listen in (b"unix://", b"unix://" + os.fsencode(sock)), "ReleaseUnavailable")
    return str(sock), int(proc.name)


@contextlib.contextmanager
def release_client(endpoint, tid):
    import socket
    import struct
    import websocket
    path, pid = endpoint
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as local:
        local.settimeout(5)
        local.connect(path)
        peer = struct.unpack("3i", local.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require(peer[:2] == (pid, os.getuid()), "ReleaseUnavailable")
        ws = websocket.create_connection("ws://localhost/", socket=local, timeout=6,
                                         suppress_origin=True, redirect_limit=0)
        serial = 0

        def call(method):
            nonlocal serial
            require(method in ("initialize", "thread/read", "thread/archive", "thread/unarchive"))
            serial += 1
            params = {"threadId": tid}
            if method == "initialize":
                params = {"clientInfo": {"name": "memory_forge", "version": "0.1.0"}}
            elif method == "thread/read":
                params["includeTurns"] = False
            ws.send(json.dumps(dict(id=serial, method=method, params=params)))
            deadline = time.monotonic() + 8
            for _ in range(100):
                remaining = deadline - time.monotonic()
                require(remaining > 0, "ReleaseUnavailable")
                ws.settimeout(remaining)
                obj = json.loads(ws.recv())
                if obj.get("id") == serial and "method" not in obj:
                    require("result" in obj and "error" not in obj, "ReleaseUnavailable")
                    return obj["result"]
            raise Refused("ReleaseUnavailable")

        try:
            call("initialize")
            ws.send('{"method":"initialized","params":{}}')
            yield call
        finally:
            ws.shutdown()


def release_state(files, tid, path):
    import sqlite3
    from pathlib import Path
    require("hist" in files and "summary" in files, "ReleaseUnavailable")
    def read(alias, sql):
        uri = Path(files[alias]).as_uri() + "?mode=ro"
        with contextlib.closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
            db.execute("PRAGMA trusted_schema=OFF")
            db.execute("PRAGMA query_only=ON")
            return db.execute(sql, {"id": tid}).fetchone()

    row = read("summary", """
        SELECT rollout_path,archived,is_pinned,project_id,cwd,name,title,thread_section_id,
               section_position,attached_thread_parent_id,
               EXISTS(SELECT 1 FROM thread_spawn_edges WHERE parent_thread_id=:id),
               EXISTS(SELECT 1 FROM threads WHERE attached_thread_parent_id=:id)
        FROM threads WHERE id=:id""")
    require(row and row[:2] == (path, 0), "ReleaseUnavailable")
    require(row[2] == 0 and row[-3:] == (None, 0, 0), "ReleaseRelated")
    turn = read("hist", """SELECT status, completed_at IS NOT NULL FROM thread_turns
                           WHERE thread_id=:id ORDER BY rollout_ordinal DESC LIMIT 1""")
    require(turn == ("completed", 1), "ReleaseBusy")
    return row


def confirm_idle(view, tid, path):
    require(view["id"] == tid and view["path"] == path, "ReleaseUnavailable")
    require(view["status"]["type"] == "idle", "ReleaseBusy")


def restore_move(call, endpoint, tid, path, archived, expected):
    # A lost archive acknowledgement can still mean the move succeeded.
    # Reconnect only to the same verified peer. Never repeat the archive.
    for attempt in range(2):
        try:
            if not os.path.lexists(path) and os.path.lexists(archived):
                with os.fdopen(os.open(archived, READ), "rb") as file:
                    regular(file.fileno(), True)
                    require(digest(file) == expected)
                if attempt:
                    with release_client(endpoint, tid) as retry:
                        retry("thread/unarchive")
                else:
                    call("thread/unarchive")
            if os.path.lexists(path) and not os.path.lexists(archived):
                with os.fdopen(os.open(path, READ), "rb") as file:
                    regular(file.fileno(), True)
                    if digest(file) == expected:
                        return
        except Exception:
            pass
        time.sleep(0.3)
    raise Refused("ReleasePending")


def move_once(call, endpoint, tid, path, archived, expected):
    try:
        call("thread/archive")
        require(not os.path.lexists(path) and os.path.lexists(archived), "ReleasePending")
    finally:
        restore_move(call, endpoint, tid, path, archived, expected)


def release_fingerprint(row):
    import hashlib
    return hashlib.sha256(json.dumps(row, separators=(",", ":")).encode()).hexdigest()


def reconcile_release(vault, token, tid, path, home, before):
    # Only a fresh, explicit write after verified restoration can retire a
    # stranded move marker. Never issue an archive or an edit during recovery.
    marker = token + ".release"
    try:
        fd = os.open(marker, READ, dir_fd=vault)
    except FileNotFoundError:
        return
    try:
        with os.fdopen(fd, "rb") as log:
            require(regular(log.fileno()).st_size <= 1024)
            saved = json.load(log, object_pairs_hook=unique)
            identity = dict(thread=tid, digest=before)
            require(isinstance(saved, dict) and saved.get("thread") == tid and saved.get("digest") == before)
        with os.fdopen(os.open(token + "." + before + ".pre-release", READ, dir_fd=vault), "rb") as backup_file:
            regular(backup_file.fileno())
            require(digest(backup_file) == before)
        require(not os.path.lexists(home + "/archived_sessions/" + os.path.basename(path)))
        current = release_state(database_files(home), tid, path)
        # P8.8 markers predate the list metadata fingerprint.
        if saved != identity:
            require(saved == dict(identity, state=release_fingerprint(current)))
        os.unlink(marker, dir_fd=vault)
        os.fsync(vault)
    except Exception as exc:
        raise Refused("ReleasePending") from exc
    raise Refused("ReleaseStopped")


def check_connection():
    # No input is expected. A closed output pipe means we lost the SSH caller.
    import select
    poll = select.poll()
    poll.register(sys.stdout.fileno(), select.POLLERR | select.POLLHUP)
    require(not poll.poll(0), "ReleaseStopped")


def release_for_save(req, home, folder, src, st, token):
    import uuid
    from pathlib import Path
    tid = req["thread"]
    path = home + "/sessions/" + req["path"]
    archived = home + "/archived_sessions/" + os.path.basename(path)
    marker = token + ".release"
    clear = req.get("clear") is True
    require(req["op"] == "edit" and req.get("release") is True and not req.get("resumed"), "Denied")
    if "turns" in req:
        require(clear and not any(k in req for k in ("role", "old", "additional")), "Denied")
    else:
        require(req.get("old") and req["text"] != req["old"]
                and req.get("role") in ("user", "assistant"), "Denied")

    def no_twins():
        require(not os.path.lexists(path + ".zst") and not os.path.lexists(archived + ".zst"),
                "Changed")

    no_twins()
    if clear:
        require(req["text"] == "" and req.get("digest"), "Denied")
    else:
        require(req["text"].strip() and req.get("digest") is None, "Denied")
    try:
        require(str(uuid.UUID(tid)) == tid and path.endswith("-" + tid + ".jsonl")
                and Path(archived).resolve() == Path(archived) and not os.path.lexists(archived),
                "ReleaseUnavailable")
        require(not os.listxattr(src.fileno()) and st.st_gid == os.getgid(), "SessionMetadata")
        # A contended Memory Forge flock is not permission to archive.
        fcntl.flock(src, fcntl.LOCK_EX | fcntl.LOCK_NB)
        files = database_files(home)
        original = release_state(files, tid, path)
        endpoint = release_endpoint(path)
        before = digest(src)
        # A clear must bind the user's inspected revision BEFORE any archive.
        verify_before(req, before)
        # Confirm every target before touching the runtime.
        if "turns" in req:
            cut = cut_turns(src, tid, req["turns"], req.get("recompact", False))
            preflight_history(files, tid, cut)
        else:
            with open(os.devnull, "wb") as sink:
                rewrite(src, sink, req)
        try:
            os.mkdir(".memory-forge-backups", 0o700, dir_fd=folder)
        except FileExistsError:
            pass
        vault = os.open(".memory-forge-backups", DIR, dir_fd=folder)
        info = os.fstat(vault)
        require(info.st_uid == os.getuid() and not info.st_mode & 0o077, "BackupMode")
        reconcile_release(vault, token, tid, path, home, before)
        for suffix in (".pending",):
            try:
                os.stat(token + suffix, dir_fd=vault, follow_symlinks=False)
            except FileNotFoundError:
                continue
            raise Refused("ProjectionPending")
        report(req, "backup")
        backup(vault, token + "." + before + ".pre-release", src, before)
        with release_client(endpoint, tid) as call:
            confirm_idle(call("thread/read")["thread"], tid, path)
            require(release_state(files, tid, path) == original, "Changed")
            require(revision(os.stat(path, follow_symlinks=False)) == revision(st), "Changed")
            no_twins()
            check_connection()
            with create(vault, marker) as log:
                log.write(json.dumps(dict(thread=tid, digest=before, state=release_fingerprint(original))).encode())
                sync(log)
            os.fsync(vault)
            # Finish restoring even when an SSH client disappears mid-move.
            previous = signal.signal(signal.SIGHUP, signal.SIG_IGN)
            try:
                def tracked(method):
                    report(req, "archive" if method == "thread/archive" else "unarchive")
                    return call(method)
                move_once(tracked, endpoint, tid, path, archived, before)
                require(release_state(database_files(home), tid, path) == original, "ReleasePending")
                os.unlink(marker, dir_fd=vault)
                os.fsync(vault)
            except Exception as exc:
                raise Refused("ReleasePending") from exc
            finally:
                signal.signal(signal.SIGHUP, previous)
        report(req, "recheck")
        restored = os.stat(path, follow_symlinks=False)
        require(restored.st_size == st.st_size and restored.st_mtime <= time.time() + 1, "Changed")
        check_connection()
        require(revision(os.stat(path, follow_symlinks=False)) == revision(restored), "Changed")
        require(release_state(database_files(home), tid, path) == original, "Changed")
        no_twins()
        # Only resume_once can pass this evidence back into run. Reopen by
        # name and verify under a new lease, never trust mtime alone.
        return dict(req, release=False, resumed=True, mtime=int(restored.st_mtime),
                    digest=before, restored_revision=revision(restored), original_state=original)
    except Refused:
        raise
    except Exception as exc:
        raise Refused("ReleaseUnavailable") from exc
