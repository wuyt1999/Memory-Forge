"""Bounded Zstandard codec for the one-shot Linux transaction."""


class PackedSession:
    MAX_FILE = 32 * 1024 * 1024
    MAX_TEXT = 64 * 1024 * 1024

    def __init__(self):
        # Fixed library name. No shell, executable search, pip or user-supplied path.
        try:
            import ctypes as ct
            self.ct = ct
            self.lib = ct.CDLL("libzstd.so.1")
            size, ptr = ct.c_size_t, ct.c_void_p
            for name, args, result in (
                ("ZSTD_decompress", [ptr, size, ptr, size], size),
                ("ZSTD_compress", [ptr, size, ptr, size, ct.c_int], size),
                ("ZSTD_compressBound", [size], size),
                ("ZSTD_isError", [size], ct.c_uint),
                ("ZSTD_getErrorCode", [size], ct.c_int),
            ):
                fn = getattr(self.lib, name)
                fn.argtypes, fn.restype = args, result
        except (ImportError, OSError, AttributeError) as exc:
            raise Refused("ZstdUnavailable") from exc

    def decode(self, data):
        require(0 < len(data) <= self.MAX_FILE, "ZstdLimit")
        # One-shot decode accepts concatenated frames and frames with unknown
        # output sizes. Never allocate based on an untrusted frame header.
        buf = self.ct.create_string_buffer(self.MAX_TEXT)
        n = self.lib.ZSTD_decompress(buf, len(buf), data, len(data))
        if self.lib.ZSTD_isError(n):
            # ZSTD_error_dstSize_tooSmall
            raise Refused("ZstdLimit" if self.lib.ZSTD_getErrorCode(n) == 70 else "InvalidRecording")
        require(0 < n <= self.MAX_TEXT, "InvalidRecording")
        return buf[:n]

    def frame(self, raw):
        require(0 < len(raw) <= self.MAX_TEXT, "ZstdLimit")
        buf = self.ct.create_string_buffer(self.lib.ZSTD_compressBound(len(raw)))
        n = self.lib.ZSTD_compress(buf, len(buf), raw, len(raw), 3)
        require(not self.lib.ZSTD_isError(n) and 0 < n <= self.MAX_FILE, "ZstdLimit")
        packed = buf[:n]
        return packed

    def encode(self, raw):
        packed = self.frame(raw)
        require(self.decode(packed) == raw, "InvalidRecording")
        return packed


    def stream(self, source):
        """Restartable decoded reader, including concatenated/unknown-size frames."""
        import io
        ct, lib = self.ct, self.lib
        size, ptr = ct.c_size_t, ct.c_void_p

        class Buffer(ct.Structure):
            _fields_ = [("data", ptr), ("size", size), ("pos", size)]

        try:
            for name, args, result in (
                    ("ZSTD_createDStream", [], ptr), ("ZSTD_freeDStream", [ptr], size),
                    ("ZSTD_initDStream", [ptr], size),
                    ("ZSTD_DCtx_setParameter", [ptr, ct.c_int, ct.c_int], size),
                    ("ZSTD_decompressStream", [ptr, ptr, ptr], size)):
                fn = getattr(lib, name)
                fn.argtypes, fn.restype = args, result
        except AttributeError as exc:
            raise Refused("ZstdUnavailable") from exc

        class Decoder(io.RawIOBase):
            def __init__(self):
                super().__init__()
                self.ctx = lib.ZSTD_createDStream()
                require(self.ctx, "ZstdUnavailable")
                require(not lib.ZSTD_isError(lib.ZSTD_initDStream(self.ctx)), "ZstdUnavailable")
                # ZSTD_d_windowLogMax. Bound working memory independently of output size.
                require(not lib.ZSTD_isError(lib.ZSTD_DCtx_setParameter(self.ctx, 100, 26)),
                        "ZstdUnavailable")
                self.chunk = Buffer()
                self.hint = 1
                self.total = 0
                source.seek(0)

            def close(self):
                if self.ctx:
                    lib.ZSTD_freeDStream(self.ctx)
                    self.ctx = None
                super().close()

            def readable(self):
                return True

            def readinto(self, buf):
                if not len(buf):
                    return 0
                output = Buffer(ct.addressof(ct.c_char.from_buffer(buf)), len(buf), 0)
                while not output.pos:
                    if self.chunk.pos == self.chunk.size:
                        data = source.read(256 * 1024)
                        if not data:
                            require(self.hint == 0 and self.total > 0, "InvalidRecording")
                            return 0
                        self.data = ct.c_char_p(data)
                        self.chunk = Buffer(ct.cast(self.data, ptr), len(data), 0)
                    pos = self.chunk.pos
                    self.hint = lib.ZSTD_decompressStream(
                        self.ctx, ct.byref(output), ct.byref(self.chunk))
                    require(not lib.ZSTD_isError(self.hint) and
                            (output.pos or pos < self.chunk.pos), "InvalidRecording")
                self.total += output.pos
                turn_bound(self.total, MAX, "TurnBytes")
                return output.pos

        class Stream:
            compressed = True

            def seek(self, offset):
                require(offset == 0)
                if hasattr(self, "reader"):
                    self.reader.close()
                self.reader = io.BufferedReader(Decoder(), 256 * 1024)
                self.pos = 0

            def read(self, n):
                data = self.reader.read(n)
                self.pos += len(data)
                return data

            def readline(self, n):
                data = self.reader.readline(n)
                self.pos += len(data)
                return data

            def tell(self):
                return self.pos

        return Stream()

    def read(self, source, thread):
        import io
        source.seek(0)
        raw = self.decode(source.read(self.MAX_FILE + 1))
        return self.validate(io.BytesIO(raw), thread)

    def validate(self, stream, thread):
        stream.seek(0)
        # A valid stream must be a complete, idle rollout for this UUID.
        started = None
        found = False
        number = 0
        while True:
            line = stream.readline(ROW + 1)
            if not line:
                break
            number += 1
            require(number <= 200000 and len(line) <= ROW, "ZstdLimit")
            if not line.strip():
                continue
            row = recording_row(line, number, False)
            payload = row.get("payload")
            if row.get("type") == "session_meta":
                require(not found and isinstance(payload, dict) and payload.get("id") == thread,
                        "Changed")
                found = True
            require(found, "InvalidRecording")
            if isinstance(payload, dict):
                started = track_activity(started, payload)
        require(found, "InvalidRecording")
        require(not started, "Active")
        stream.seek(0)
        return stream


def packed_guard(name, folder, req):
    if not name.endswith(".jsonl.zst"):
        return
    require(not req.get("release"), "Denied")
    if req["op"] == "edit":
        # Both clears and replacements must match an inspected compressed revision.
        require(req.get("digest"), "Denied")
        if req.get("clear") is True:
            require(req.get("text") == "", "Denied")
        else:
            text = req.get("text")
            require(req.get("clear") is False and not req.get("additional")
                    and req.get("turns") is None and isinstance(text, str) and text.strip()
                    and text != req.get("old") and len(text.encode()) <= 16384, "Denied")
    # Plain rollouts take precedence, even if a twin appeared after listing.
    try:
        os.stat(name[:-4], dir_fd=folder, follow_symlinks=False)
    except FileNotFoundError:
        return
    raise Refused("Changed")


def stage_recording(req, src, out, saved=None):
    """Keep raw backup/lease I/O separate from decoded SQLite coordinates."""
    import io
    codec = PackedSession() if req["path"].endswith(".jsonl.zst") else None
    if saved is not None:
        require(digest(saved, out) == req["backup"], "Changed")
        if codec:
            before = codec.validate(codec.stream(src), req["thread"])
            after = codec.validate(codec.stream(out), req["thread"])
            out.seek(0, os.SEEK_END)
            return None, before, after
        return None, src, out
    if req.get("turns") is not None:
        return stage_turns(req, src, out, codec)

    before = codec.read(src, req["thread"]) if codec else src
    require(req["role"] in ("user", "assistant") and req["old"])
    require(req["text"] == "" if req.get("clear") is True else req["text"].strip())
    after = io.BytesIO() if codec else out
    compacted = rewrite(before, after, req)
    if codec:
        out.write(codec.encode(after.getvalue()))
    return compacted, before, after
