// Default (non-byte) readable streams. Source callbacks and read requests
// share the document's Promise job queue.
(function (global) {
    const slot = Symbol("stream state");
    const owner = Symbol("reader state");
    const token = Symbol("controller");
    const end = () => ({ value: undefined, done: true });

    function deferred() {
        const request = {};
        request.promise = new Promise((resolve, reject) => {
            request.resolve = resolve;
            request.reject = reject;
        });
        return request;
    }

    function finish(s, status, error) {
        if (s.status !== "readable") return;
        s.status = status;
        s.error = error;
        s.queue = [];
        s.total = 0;
        s.source = null;
        s.controller = null;
        const failed = status === "errored";
        if (s.reader) {
            const closed = s.reader.closed;
            if (failed) closed.reject(error);
            else closed.resolve();
        }
        for (const read of s.reads) {
            if (failed) read.reject(error);
            else read.resolve(end());
        }
        s.reads = [];
    }

    function pull(s) {
        if (!s.started || s.status !== "readable" || s.closing || !s.source.pull) return;
        if (!s.reads.length && s.total >= s.limit) return;
        if (s.pulling) {
            s.again = true;
            return;
        }
        s.pulling = true;
        let result;
        try {
            result = s.source.pull(s.controller);
        } catch (error) {
            finish(s, "errored", error);
            return;
        }
        Promise.resolve(result).then(() => {
            s.pulling = false;
            if (s.again) {
                s.again = false;
                pull(s);
            }
        }, error => finish(s, "errored", error));
    }

    function cancelStream(s, reason) {
        if (s.status === "closed") return Promise.resolve();
        if (s.status === "errored") return Promise.reject(s.error);
        const source = s.source;
        finish(s, "closed");
        try {
            return Promise.resolve(source.cancel && source.cancel(reason)).then(() => undefined);
        } catch (error) {
            return Promise.reject(error);
        }
    }

    class ReadableStreamDefaultController {
        constructor(key, state) {
            if (key !== token) throw new TypeError("Illegal constructor");
            this[slot] = state;
        }
        get desiredSize() {
            const s = this[slot];
            if (s.status === "errored") return null;
            return s.status === "closed" ? 0 : s.limit - s.total;
        }
        enqueue(value) {
            const s = this[slot];
            if (s.closing || s.status !== "readable") throw new TypeError("Stream is not open");
            if (s.reads.length) {
                s.reads.shift().resolve({ value, done: false });
            } else {
                try {
                    const size = s.size ? Number(s.size(value)) : 1;
                    if (!Number.isFinite(size) || size < 0) throw new RangeError("Invalid chunk size");
                    s.queue.push({ value, size });
                    s.total += size;
                } catch (error) {
                    finish(s, "errored", error);
                    throw error;
                }
            }
            pull(s);
        }
        close() {
            const s = this[slot];
            if (s.closing || s.status !== "readable") throw new TypeError("Stream is not open");
            s.closing = true;
            if (!s.queue.length) finish(s, "closed");
        }
        error(reason) {
            finish(this[slot], "errored", reason);
        }
    }

    class ReadableStreamDefaultReader {
        constructor(stream) {
            const s = stream && stream[slot];
            if (!s || s.reader) throw new TypeError("Expected an unlocked stream");
            const closed = deferred();
            this[owner] = { stream: s, closed };
            s.reader = this[owner];
            if (s.status === "closed") closed.resolve();
            if (s.status === "errored") closed.reject(s.error);
        }
        get closed() {
            return this[owner].closed.promise;
        }
        read() {
            const s = this[owner].stream;
            if (!s) return Promise.reject(new TypeError("Reader was released"));
            if (s.status === "closed") return Promise.resolve(end());
            if (s.status === "errored") return Promise.reject(s.error);
            if (s.queue.length) {
                const chunk = s.queue.shift();
                s.total = Math.max(0, s.total - chunk.size);
                if (s.closing && !s.queue.length) finish(s, "closed");
                else pull(s);
                return Promise.resolve({ value: chunk.value, done: false });
            }
            const read = deferred();
            s.reads.push(read);
            pull(s);
            return read.promise;
        }
        cancel(reason) {
            const s = this[owner].stream;
            if (!s) return Promise.reject(new TypeError("Reader was released"));
            return cancelStream(s, reason);
        }
        releaseLock() {
            const reader = this[owner];
            const s = reader.stream;
            if (!s) return;
            const error = new TypeError("Reader was released");
            if (s.status !== "readable") reader.closed = deferred();
            reader.closed.reject(error);
            for (const read of s.reads) read.reject(error);
            s.reads = [];
            s.reader = null;
            reader.stream = null;
        }
    }

    class ReadableStream {
        constructor(source = {}, strategy = {}) {
            if (source.type !== undefined) throw new TypeError("Unsupported stream type");
            const limit = strategy.highWaterMark === undefined ? 1 : Number(strategy.highWaterMark);
            if (!(limit >= 0)) throw new RangeError("Invalid highWaterMark");
            const s = {
                source, limit, size: strategy.size, reads: [], queue: [], total: 0,
                status: "readable", reader: null, started: false, closing: false,
                pulling: false, again: false
            };
            this[slot] = s;
            s.controller = new ReadableStreamDefaultController(token, s);
            const start = source.start && source.start(s.controller);
            Promise.resolve(start).then(() => {
                s.started = true;
                pull(s);
            }, error => finish(s, "errored", error));
        }
        get locked() {
            return !!this[slot].reader;
        }
        getReader(options = {}) {
            if (options.mode !== undefined) throw new TypeError("Unsupported reader mode");
            return new ReadableStreamDefaultReader(this);
        }
        cancel(reason) {
            if (this.locked) return Promise.reject(new TypeError("Stream is locked"));
            return cancelStream(this[slot], reason);
        }
    }

    global.ReadableStream = ReadableStream;
    global.ReadableStreamDefaultController = ReadableStreamDefaultController;
    global.ReadableStreamDefaultReader = ReadableStreamDefaultReader;
})(globalThis);
