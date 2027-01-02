// The document's timeline currently exposes User Timing entries only.
// Keep observer queues separate from the timeline so clearMarks and
// clearMeasures never discard a pending notification.
(function (global) {
    const timeline = global.performance;
    const supported = Object.freeze(["mark", "measure"]);
    const observers = new Set();
    const state = Symbol("observer state");
    const records = Symbol("entry list");
    const schedule = global.setTimeout;
    const pastEntries = timeline.getEntriesByType;
    const notifyError = global.reportError;
    let scheduled = false;

    class PerformanceObserverEntryList {
        constructor(key, entries) {
            if (key !== records) throw new TypeError("Illegal constructor");
            this[records] = entries.sort((a, b) => a.startTime - b.startTime);
        }
        getEntries() {
            return this[records].slice();
        }
        getEntriesByType(type) {
            return this[records].filter(e => e.entryType === type);
        }
        getEntriesByName(name, type) {
            return this[records].filter(e => e.name === name &&
                (type === undefined || e.entryType === type));
        }
    }

    function deliver() {
        scheduled = false;
        // Snapshot registrations, not their buffers. A callback can disconnect
        // another observer or queue additional work for a later task.
        for (const observer of Array.from(observers)) {
            const data = observer[state];
            if (!data.pending.length) continue;
            const batch = data.pending;
            data.pending = [];
            const list = new PerformanceObserverEntryList(records, batch);
            try {
                data.callback.call(observer, list, observer, { droppedEntriesCount: 0 });
            } catch (error) {
                notifyError(error);
            }
        }
    }

    function enqueue(data, entry) {
        data.pending.push(entry);
        if (!scheduled) {
            scheduled = true;
            schedule(deliver, 0);
        }
    }

    class PerformanceObserver {
        constructor(callback) {
            if (typeof callback !== "function") throw new TypeError("Expected a callback");
            this[state] = { callback, mode: null, types: new Set(), pending: [] };
        }
        observe(options) {
            const { type, entryTypes, buffered } = options;
            const multiple = entryTypes !== undefined;
            if (multiple === (type !== undefined) || (multiple && buffered !== undefined)) {
                throw new TypeError("Expected either type or entryTypes");
            }
            if (multiple && (!entryTypes || typeof entryTypes !== "object" ||
                typeof entryTypes[Symbol.iterator] !== "function")) {
                throw new TypeError("entryTypes must be a sequence");
            }
            const data = this[state];
            if (data.mode !== null && data.mode !== multiple) {
                throw new DOMException("Cannot change observer mode", "InvalidModificationError");
            }
            data.mode = multiple;
            if (multiple) {
                const types = Array.from(entryTypes).filter(t => supported.includes(t));
                if (!types.length) return;
                data.types = new Set(types);
            } else {
                if (!supported.includes(type)) return;
                data.types.add(type);
            }
            observers.add(this);
            if (buffered) {
                for (const entry of pastEntries.call(timeline, type)) enqueue(data, entry);
            }
        }
        takeRecords() {
            const data = this[state];
            const pending = data.pending;
            data.pending = [];
            return pending;
        }
        disconnect() {
            observers.delete(this);
            this[state].types.clear();
            this[state].pending = [];
        }
    }
    Object.defineProperty(PerformanceObserver, "supportedEntryTypes", { value: supported });
    global.PerformanceObserver = PerformanceObserver;
    global.PerformanceObserverEntryList = PerformanceObserverEntryList;

    function observeEntry(method) {
        return function (...args) {
            const entry = method.apply(timeline, args);
            for (const observer of observers) {
                const data = observer[state];
                if (data.types.has(entry.entryType)) enqueue(data, entry);
            }
            return entry;
        };
    }
    timeline.mark = observeEntry(timeline.mark);
    timeline.measure = observeEntry(timeline.measure);
})(globalThis);
