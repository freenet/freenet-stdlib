/** Default chunk payload size: 256 KiB (matches Rust CHUNK_SIZE). */
export const CHUNK_SIZE = 256 * 1024;

/** Messages larger than this are chunked (matches Rust CHUNK_THRESHOLD). */
export const CHUNK_THRESHOLD = 512 * 1024;

/** Maximum total_chunks accepted from the wire. */
export const MAX_TOTAL_CHUNKS = 256;

/** Maximum concurrent streams in a single ReassemblyBuffer. */
export const MAX_CONCURRENT_STREAMS = 8;

export class StreamError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "StreamError";
  }
}

interface StreamState {
  chunks: (Uint8Array | null)[];
  total: number;
  received: number;
  lastActivity: number;
}

/**
 * How long an incomplete stream may go without a new chunk before it is
 * discarded (60 seconds, matches Rust STREAM_TTL). The whole transfer may take
 * longer.
 */
const STREAM_TTL_MS = 60_000;

/** How many expired streams are remembered (matches Rust MAX_EXPIRED_STREAMS). */
const MAX_EXPIRED_STREAMS = 64;

/**
 * Reassembly buffer keyed by stream ID. Supports concurrent streams.
 * Port of Rust's ReassemblyBuffer from rust/src/client_api/streaming.rs.
 */
export class ReassemblyBuffer {
  private streams = new Map<number, StreamState>();
  /**
   * Streams discarded while incomplete, oldest first, each with whether a late
   * chunk has already been reported.
   */
  private expired = new Map<number, boolean>();

  /**
   * Feed a chunk into the buffer. Returns the fully reassembled payload
   * when all chunks for a stream have arrived, or null if more chunks needed.
   *
   * An incomplete stream that gets no chunk for 60 seconds is discarded when a
   * chunk of another stream arrives. The first late chunk of a discarded stream
   * throws; the rest of that transfer is ignored, so one lost transfer is
   * reported once. Chunk 0 starts the stream afresh.
   */
  receiveChunk(
    streamId: number,
    index: number,
    total: number,
    data: Uint8Array
  ): Uint8Array | null {
    if (total === 0) {
      throw new StreamError("total_chunks is zero");
    }
    if (total > MAX_TOTAL_CHUNKS) {
      throw new StreamError(
        `total_chunks ${total} exceeds maximum ${MAX_TOTAL_CHUNKS}`
      );
    }
    if (index >= total) {
      throw new StreamError(
        `chunk index ${index} out of range for stream ${streamId} (total ${total})`
      );
    }

    this.evictStale(streamId);
    if (this.isLateChunk(streamId, index, total)) {
      return null;
    }

    if (
      !this.streams.has(streamId) &&
      this.streams.size >= MAX_CONCURRENT_STREAMS
    ) {
      throw new StreamError(
        `too many concurrent streams (${this.streams.size}), maximum is ${MAX_CONCURRENT_STREAMS}`
      );
    }

    let state = this.streams.get(streamId);
    if (!state) {
      state = {
        chunks: new Array(total).fill(null),
        total,
        received: 0,
        lastActivity: Date.now(),
      };
      this.streams.set(streamId, state);
    }

    if (state.total !== total) {
      throw new StreamError(
        `total_chunks mismatch for stream ${streamId} (expected ${state.total}, got ${total})`
      );
    }

    if (state.chunks[index] !== null) {
      throw new StreamError(
        `duplicate chunk index ${index} for stream ${streamId}`
      );
    }

    state.chunks[index] = data;
    state.received += 1;
    state.lastActivity = Date.now();

    if (state.received === state.total) {
      this.streams.delete(streamId);
      let totalLen = 0;
      for (const chunk of state.chunks) {
        totalLen += chunk!.length;
      }
      const result = new Uint8Array(totalLen);
      let offset = 0;
      for (const chunk of state.chunks) {
        result.set(chunk!, offset);
        offset += chunk!.length;
      }
      return result;
    }

    return null;
  }

  /** Remove a stream by ID, returning true if it existed. */
  removeStream(streamId: number): boolean {
    return this.streams.delete(streamId);
  }

  /**
   * Discards streams that have gone quiet, except `current`: its next chunk has
   * just arrived, so however long that took, the transfer is alive.
   */
  private evictStale(current: number): void {
    const now = Date.now();
    for (const [id, state] of this.streams) {
      if (id !== current && now - state.lastActivity >= STREAM_TTL_MS) {
        this.streams.delete(id);
        this.expired.set(id, false);
      }
    }
    for (const id of this.expired.keys()) {
      if (this.expired.size <= MAX_EXPIRED_STREAMS) break;
      this.expired.delete(id);
    }
  }

  /**
   * Whether this chunk belongs to an expired stream and must be ignored.
   * Without this, a late chunk would open a new stream that can never complete,
   * and the transfer would be lost without an error.
   */
  private isLateChunk(streamId: number, index: number, total: number): boolean {
    const reported = this.expired.get(streamId);
    if (reported === undefined) return false;
    if (index === 0) {
      this.expired.delete(streamId);
      return false;
    }
    if (index + 1 === total) {
      this.expired.delete(streamId);
    } else {
      this.expired.set(streamId, true);
    }
    if (!reported) {
      throw new StreamError(
        `stream ${streamId} expired: no chunk arrived for too long, so the transfer was discarded and has to be retried`
      );
    }
    return true;
  }
}
