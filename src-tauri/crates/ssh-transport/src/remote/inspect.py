"""One Linux Codex transaction. Input and output are bounded JSON on stdio."""
import fcntl
import hashlib
import json
import os
import signal
import secrets
import stat
import sys
import time

DIR = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
READ = os.O_NOFOLLOW | os.O_RDONLY | os.O_NONBLOCK
MAX = 1024 * 1024 * 1024
ROW = 16 * 1024 * 1024


class Refused(Exception):
    pass


def require(ok, reason="Denied"):
    if not ok:
        raise Refused(reason)


def private_tree(nodes, uid, gid):
    # Only the verified sessions root can shield inherited group-write bits.
    return (bool(nodes) and stat.S_IMODE(nodes[0].st_mode) == 0o700
            and all(n.st_uid == uid and n.st_gid == gid and
                    not n.st_mode & 0o7002 for n in nodes))


def parent(path, root, database=False):
    require(path.startswith("/"), "SessionPath")
    fd = os.open("/", DIR)
    nodes = []
    boundary = len(root[1:].split("/"))
    for depth, name in enumerate(path[1:].split("/"), 1):
        require(name not in ("", ".", ".."))
        child = os.open(name, os.O_PATH | os.O_NOFOLLOW | os.O_DIRECTORY, dir_fd=fd)
        os.close(fd)
        fd = child
        if depth >= boundary:
            nodes.append(os.fstat(fd))
    info = os.fstat(fd)
    private = private_tree(nodes, os.getuid(), os.getgid())
    require(info.st_uid == os.getuid(), "SessionOwner")
    folder = os.open(".", DIR, dir_fd=fd)
    os.close(fd)
    if not private and info.st_mode & 0o022:
        if not database or not private_database_home(folder, path, info):
            os.close(folder)
            raise Refused("DirectoryMode")
    return folder, private


def regular(fd, private=False):
    st = os.fstat(fd)
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1, "FileLinks")
    require(st.st_uid == os.getuid(), "SessionOwner")
    allowed_group = private and st.st_gid == os.getgid()
    require(not st.st_mode & (0o7002 if allowed_group else 0o7022), "FileMode")
    require(0 < st.st_size <= MAX, "Limit")
    return st


def revision(st):
    return (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)


def digest(file, copy=None):
    file.seek(0)
    sha = hashlib.sha256()
    total = 0
    while True:
        data = file.read(256 * 1024)
        if not data:
            return sha.hexdigest()
        total += len(data)
        require(total <= MAX, "Limit")
        sha.update(data)
        if copy:
            copy.write(data)


def parts(payload):
    kind = payload.get("type")
    if kind == "item_completed":
        item = payload.get("item") or {}
        role = {"UserMessage": "user", "AgentMessage": "assistant"}.get(item.get("type"))
        if role:
            if isinstance(item.get("text"), str):
                yield role, "completed", item, "text"
            for _, _, part, field in parts(dict(item, type="message", role=role)):
                yield role, "completed", part, field
    elif kind in ("user_message", "agent_message"):
        yield ("user" if kind == "user_message" else "assistant", "event", payload, "message")
    elif kind == "message" and payload.get("role") in ("user", "assistant"):
        role = payload["role"]
        content = payload.get("content")
        if isinstance(content, str):
            yield (role, "response", payload, "content")
        elif isinstance(content, list):
            for item in content:
                if isinstance(item, dict) and item.get("type", "text") in ("input_text", "output_text", "text"):
                    yield (role, "response", item, "text")


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "InvalidRecording")
    return obj


def rewrite(src, dst, req):
    seen = set()
    turn = 0
    anchor = None
    ordinal = -1
    compacted = False
    found = False
    src.seek(0)
    while True:
        line = src.readline(ROW + 1)
        if not line:
            break
        require(len(line) <= ROW and src.tell() <= MAX, "Limit")
        ordinal += 1
        if line.strip():
            row = json.loads(line.decode("utf-8"), object_pairs_hook=unique)
            if seen and row.get("type") == "compacted":
                compacted = True
            payload = row.get("payload")
            if isinstance(payload, dict):
                if row.get("type") == "session_meta" or payload.get("type") == "session_meta":
                    require(payload.get("id") == req["thread"], "Changed")
                    found = True
                if payload.get("type") in ("task_started", "task_complete", "turn_aborted"):
                    turn += 1
                changed = False
                for role, kind, part, field in parts(payload):
                    if role != req["role"] or part.get(field) != req["old"]:
                        continue
                    require(kind not in seen, "Ambiguous")
                    if anchor is None:
                        anchor = (turn, ordinal)
                    require(turn == anchor[0] and ordinal - anchor[1] <= 3, "Ambiguous")
                    require(payload.get("thread_id", req["thread"]) == req["thread"], "Changed")
                    require(not part.get("text_elements"), "Ambiguous")
                    seen.add(kind)
                    part[field] = req["text"]
                    changed = True
                if changed:
                    end = b"\r\n" if line.endswith(b"\r\n") else b"\n" if line.endswith(b"\n") else b""
                    line = json.dumps(row, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode() + end
                    require(len(line) <= ROW, "Limit")
        dst.write(line)
    require(found and seen, "Changed")
    return compacted


def create(folder, name):
    fd = os.open(name, os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_RDWR, 0o600, dir_fd=folder)
    return os.fdopen(fd, "w+b")


def sync(file):
    file.flush()
    os.fsync(file.fileno())


def backup(folder, name, src, expected):
    try:
        out = create(folder, name)
    except FileExistsError:
        with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as existing:
            regular(existing.fileno())
            require(digest(existing) == expected, "Changed")
        return
    try:
        with out:
            require(digest(src, out) == expected, "Changed")
            sync(out)
        with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as saved:
            regular(saved.fileno())
            require(digest(saved) == expected, "Changed")
        os.fsync(folder)
    except BaseException:
        os.unlink(name, dir_fd=folder)
        raise


def verify_before(req, before):
    inline = (req["op"] == "edit" and not req.get("clear")
              and req.get("digest") is None and req["text"].strip())
    if not inline:
        require(before == req.get("digest"), "Changed")


def projection_backup(vault, name):
    try:
        fd = os.open(name, READ, dir_fd=vault)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as data:
        require(regular(fd).st_size <= 4 * ROW, "ProjectionConflict")
        return json.load(data, object_pairs_hook=unique)


@contextlib.contextmanager
def coordinated_write(home, req, src, out, vault, token, before, after):
    marker = token + ".pending"
    try:
        os.stat(marker, dir_fd=vault, follow_symlinks=False)
    except FileNotFoundError:
        pass
    else:
        raise Refused("ProjectionPending")
    files = database_files(home)
    previous = None
    if req["op"] == "restore":
        previous = projection_backup(vault, token + "." + before + "." + after + ".sync")
    pending = False
    published = [False]

    def persist(saved):
        nonlocal pending
        filename = token + "." + after + "." + before + ".sync"
        payload = json.dumps(saved, ensure_ascii=False, separators=(",", ":")).encode()
        require(len(payload) <= 4 * ROW, "Limit")
        temp = ".sync-" + secrets.token_hex(16)
        with create(vault, temp) as data:
            data.write(payload)
            sync(data)
        os.replace(temp, filename, src_dir_fd=vault, dst_dir_fd=vault)
        with create(vault, marker) as data:
            pending = True
            data.write((before + " " + after).encode())
            sync(data)
        os.fsync(vault)

    try:
        with projections(files, home + "/sessions/" + req["path"], req["thread"],
                         src, out, previous, persist, req["op"] == "restore"):
            yield published
    except BaseException as exc:
        if pending and published[0]:
            # WAL databases and rename are not one crash-atomic operation.
            # Keep both proofs and block blind retries after an uncertain commit.
            raise Refused("ProjectionPending") from exc
        if pending:
            os.unlink(marker, dir_fd=vault)
        raise
    if pending:
        os.unlink(marker, dir_fd=vault)
        os.fsync(vault)


def lock_status(src, st):
    # Keep the lease for an actual write. The probe releases it on file close.
    try:
        fcntl.flock(src, fcntl.LOCK_EX | fcntl.LOCK_NB)
        signal.signal(signal.SIGIO, signal.SIG_IGN)
        fcntl.fcntl(src, fcntl.F_SETLEASE, fcntl.F_RDLCK)
    except BlockingIOError:
        return {"status": "occupied"}
    age = time.time() - st.st_mtime
    if age < 60:
        return {"status": "recent", "seconds": 60 - max(0, int(age))}
    return {"status": "free"}


def resume_once(resumed):
    require(resumed.get("resumed") and resumed["release"] is False and resumed.get("digest"), "ReleaseStopped")
    try:
        return run(resumed)
    except Refused as error:
        if str(error) == "Active":
            raise Refused("ReleaseStopped") from error
        raise


def run(req):
    os.umask(0o077)
    require(os.getuid() != 0, "SessionRoot")
    path = req["path"]
    require(path.endswith(".jsonl") and all(p not in ("", ".", "..") for p in path.split("/")))
    home = req["home"] or os.path.expanduser("~") + "/.codex"
    directory, name = (home + "/sessions/" + path).rsplit("/", 1)
    folder, private = parent(directory, home + "/sessions")
    with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as src:
        st = regular(src.fileno(), private)
        require(st.st_size == req["size"] and int(st.st_mtime) == req["mtime"], "Changed")
        require(hashlib.sha256(src.read(req["length"])).hexdigest() == req["prefix"], "Changed")
        token = hashlib.sha256(path.encode()).hexdigest()
        store = ".memory-forge-backups"
        op = req["op"]
        require(op in ("probe", "inspect", "edit", "restore"))
        if op != "inspect":
            require(st.st_mode & 0o200, "SessionMetadata")
            status = lock_status(src, st)
            if op == "probe":
                require(revision(os.fstat(src.fileno())) == revision(st), "Changed")
                return status
            if status["status"] == "occupied" and req.get("release") is True:
                resumed = release_for_save(req, home, folder, src, st, token)
                src.close()
                return resume_once(resumed)
            require(status["status"] == "free", "Active")
            require(not os.listxattr(src.fileno()) and st.st_gid == os.getgid(), "SessionMetadata")
        before = digest(src)
        require(revision(regular(src.fileno(), private)) == revision(st), "Changed")
        key = token + "." + before + "."
        if op == "inspect":
            try:
                vault = os.open(store, DIR, dir_fd=folder)
            except FileNotFoundError:
                return {"digest": before, "backups": []}
            info = os.fstat(vault)
            require(info.st_uid == os.getuid() and info.st_mode & 0o077 == 0, "BackupMode")
            items = []
            with os.scandir(vault) as entries:
                for entry in entries:
                    if entry.name.startswith(key) and entry.name.endswith(".bak") and entry.is_file(follow_symlinks=False):
                        val = entry.name[len(key):-4]
                        if len(val) == 64 and all(ch in "0123456789abcdef" for ch in val):
                            try:
                                stamp = entry.stat(follow_symlinks=False).st_mtime_ns // 1000000
                            except FileNotFoundError:
                                continue
                            items.append((max(0, stamp), val))
                            if len(items) == 32:
                                break
            items.sort(reverse=True)
            return {"digest": before, "backups": [v for _, v in items],
                    "backupTimes": [t for t, _ in items]}
        # Inline saves validate the displayed revision and old message in this
        # locked transaction. Destructive actions still require an inspected digest.
        verify_before(req, before)
        try:
            os.mkdir(store, 0o700, dir_fd=folder)
        except FileExistsError:
            pass
        vault = os.open(store, DIR, dir_fd=folder)
        info = os.fstat(vault)
        require(info.st_uid == os.getuid() and info.st_mode & 0o077 == 0, "BackupMode")
        reconcile_release(vault, token, req["thread"], directory + "/" + name, home, before)
        temp = ".mf-" + secrets.token_hex(16)
        out = create(folder, temp)
        try:
            with out:
                compacted = None
                if op == "edit":
                    require(req["role"] in ("user", "assistant") and req["old"])
                    require(req["text"] == "" if req.get("clear") is True else req["text"].strip())
                    compacted = rewrite(src, out, req)
                else:
                    val = req["backup"]
                    require(len(val) == 64 and all(ch in "0123456789abcdef" for ch in val))
                    with os.fdopen(os.open(key + val + ".bak", READ, dir_fd=vault), "rb") as saved:
                        regular(saved.fileno())
                        require(digest(saved, out) == val, "Changed")
                require(out.tell() <= MAX, "Limit")
                os.fchmod(out.fileno(), stat.S_IMODE(st.st_mode))
                sync(out)
                after = digest(out)
                require(before != after, "Changed")
                backup(vault, token + "." + after + "." + before + ".bak", src, before)
                os.fsync(folder)
                with coordinated_write(home, req, src, out, vault, token, before, after) as published:
                    # Repeat the no-follow walk immediately before replacement.
                    current, still_private = parent(directory, home + "/sessions")
                    try:
                        require(private == still_private and os.path.samestat(os.fstat(current), os.fstat(folder)), "Changed")
                    finally:
                        os.close(current)
                    require(revision(os.stat(name, dir_fd=folder, follow_symlinks=False)) == revision(st), "Changed")
                    require(revision(os.stat(temp, dir_fd=folder, follow_symlinks=False)) == revision(regular(out.fileno(), private)), "Changed")
                    require(fcntl.fcntl(src, fcntl.F_GETLEASE) == fcntl.F_RDLCK, "Active")
                    if req.get("resumed"):
                        connected_wait()
                    os.replace(temp, name, src_dir_fd=folder, dst_dir_fd=folder)
                    published[0] = True
                    temp = None
                    os.fsync(folder)
                    with os.fdopen(os.open(name, READ, dir_fd=folder), "rb") as result:
                        final = regular(result.fileno(), private)
                        prefix = hashlib.sha256(result.read(4096)).hexdigest()
                        require(digest(result) == after, "SessionIO")
                        require(revision(os.fstat(result.fileno())) == revision(final), "SessionIO")
                receipt = {"digest": after, "backups": [before],
                           "revision": {"before": before, "size": final.st_size,
                                        "modified": int(final.st_mtime), "prefix": prefix}}
                if compacted is not None:
                    receipt["compacted"] = compacted
                return receipt
        finally:
            if temp:
                os.unlink(temp, dir_fd=folder)


if __name__ == "__main__":
    try:
        print(json.dumps(run(json.loads(sys.stdin.buffer.read(256 * 1024 + 1)))))
    except Refused as error:
        print(json.dumps({"error": str(error)}))
    except BlockingIOError:
        print('{"error":"Active"}')
    except PermissionError:
        print('{"error":"SessionAccess"}')
    except (FileNotFoundError, NotADirectoryError):
        print('{"error":"SessionPath"}')
    except (AttributeError, NotImplementedError):
        print('{"error":"SessionUnsupported"}')
    except (ValueError, UnicodeError):
        print('{"error":"InvalidRecording"}')
    except Exception:
        print('{"error":"SessionIO"}')
