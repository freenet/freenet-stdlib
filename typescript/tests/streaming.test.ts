import {
  ReassemblyBuffer,
  MAX_TOTAL_CHUNKS,
  MAX_CONCURRENT_STREAMS,
} from "../src/streaming";

describe("ReassemblyBuffer", () => {
  test("single chunk completes immediately", () => {
    const buf = new ReassemblyBuffer();
    const data = new Uint8Array([1, 2, 3, 4, 5]);
    const result = buf.receiveChunk(1, 0, 1, data);
    expect(result).not.toBeNull();
    expect(result!).toEqual(data);
  });

  test("multi-chunk reassembly in order", () => {
    const buf = new ReassemblyBuffer();
    expect(buf.receiveChunk(1, 0, 3, new Uint8Array([1, 2, 3]))).toBeNull();
    expect(buf.receiveChunk(1, 1, 3, new Uint8Array([4, 5, 6]))).toBeNull();
    const result = buf.receiveChunk(1, 2, 3, new Uint8Array([7, 8, 9]));
    expect(result).toEqual(new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9]));
  });

  test("multi-chunk reassembly out of order", () => {
    const buf = new ReassemblyBuffer();
    expect(buf.receiveChunk(1, 2, 3, new Uint8Array([5, 6]))).toBeNull();
    expect(buf.receiveChunk(1, 0, 3, new Uint8Array([1, 2]))).toBeNull();
    const result = buf.receiveChunk(1, 1, 3, new Uint8Array([3, 4]));
    expect(result).toEqual(new Uint8Array([1, 2, 3, 4, 5, 6]));
  });

  test("throws on zero total chunks", () => {
    const buf = new ReassemblyBuffer();
    expect(() => buf.receiveChunk(1, 0, 0, new Uint8Array([1]))).toThrow(
      "total_chunks is zero"
    );
  });

  test("throws on total chunks too large", () => {
    const buf = new ReassemblyBuffer();
    expect(() =>
      buf.receiveChunk(1, 0, MAX_TOTAL_CHUNKS + 1, new Uint8Array([1]))
    ).toThrow("exceeds maximum");
  });

  test("throws on index out of range", () => {
    const buf = new ReassemblyBuffer();
    expect(() => buf.receiveChunk(1, 5, 3, new Uint8Array([1]))).toThrow(
      "out of range"
    );
  });

  test("throws on duplicate chunk", () => {
    const buf = new ReassemblyBuffer();
    buf.receiveChunk(1, 0, 3, new Uint8Array([1]));
    expect(() => buf.receiveChunk(1, 0, 3, new Uint8Array([2]))).toThrow(
      "duplicate"
    );
  });

  test("throws on total mismatch", () => {
    const buf = new ReassemblyBuffer();
    buf.receiveChunk(1, 0, 3, new Uint8Array([1]));
    expect(() => buf.receiveChunk(1, 1, 5, new Uint8Array([2]))).toThrow(
      "mismatch"
    );
  });

  test("throws on too many concurrent streams", () => {
    const buf = new ReassemblyBuffer();
    for (let i = 0; i < MAX_CONCURRENT_STREAMS; i++) {
      buf.receiveChunk(i, 0, 2, new Uint8Array([1]));
    }
    expect(() =>
      buf.receiveChunk(MAX_CONCURRENT_STREAMS, 0, 2, new Uint8Array([1]))
    ).toThrow("too many concurrent");
  });

  test("removeStream cleans up and allows reuse", () => {
    const buf = new ReassemblyBuffer();
    buf.receiveChunk(1, 0, 3, new Uint8Array([1]));
    expect(buf.removeStream(1)).toBe(true);
    expect(buf.removeStream(1)).toBe(false);
    buf.receiveChunk(1, 0, 2, new Uint8Array([4]));
  });

  test("completed stream is automatically cleaned up", () => {
    const buf = new ReassemblyBuffer();
    buf.receiveChunk(1, 0, 1, new Uint8Array([1]));
    expect(buf.removeStream(1)).toBe(false);
  });

  describe("expiry", () => {
    const TTL = 60_000;
    const byte = (n: number) => new Uint8Array([n]);
    let now = 0;

    beforeEach(() => {
      now = 1_000_000;
      jest.spyOn(Date, "now").mockImplementation(() => now);
    });
    afterEach(() => {
      jest.restoreAllMocks();
    });

    test("a slow stream with steady chunks completes", () => {
      const buf = new ReassemblyBuffer();
      for (let i = 0; i < 6; i++) {
        expect(buf.receiveChunk(1, i, 7, byte(i))).toBeNull();
        now += TTL / 2;
        // Another stream's chunk runs the eviction that must spare stream 1.
        buf.receiveChunk(100 + i, 0, 1, byte(0));
      }
      expect(buf.receiveChunk(1, 6, 7, byte(6))).toEqual(
        new Uint8Array([0, 1, 2, 3, 4, 5, 6])
      );
    });

    test("a very late chunk does not evict its own stream", () => {
      const buf = new ReassemblyBuffer();
      buf.receiveChunk(1, 0, 2, byte(1));
      now += TTL * 3;
      expect(buf.receiveChunk(1, 1, 2, byte(2))).toEqual(new Uint8Array([1, 2]));
    });

    test("an expired stream is reported once, then ignored", () => {
      const buf = new ReassemblyBuffer();
      buf.receiveChunk(1, 0, 4, byte(1));
      now += TTL;
      buf.receiveChunk(2, 0, 2, byte(1)); // evicts stream 1

      expect(() => buf.receiveChunk(1, 1, 4, byte(2))).toThrow("expired");
      // The client removes the stream after an error.
      expect(buf.removeStream(1)).toBe(false);
      expect(buf.receiveChunk(1, 2, 4, byte(3))).toBeNull();
      expect(buf.receiveChunk(1, 3, 4, byte(4))).toBeNull();
      expect(buf.removeStream(1)).toBe(false); // late chunks opened no stream

      expect(buf.receiveChunk(2, 1, 2, byte(2))).toEqual(new Uint8Array([1, 2]));
    });

    test("an expired stream id can be reused from chunk 0", () => {
      const buf = new ReassemblyBuffer();
      buf.receiveChunk(1, 0, 3, byte(9));
      now += TTL;
      buf.receiveChunk(2, 0, 1, byte(0)); // evicts stream 1
      buf.receiveChunk(1, 0, 2, byte(1));
      expect(buf.receiveChunk(1, 1, 2, byte(2))).toEqual(new Uint8Array([1, 2]));
    });

    test("stale streams free their slots", () => {
      const buf = new ReassemblyBuffer();
      for (let round = 0; round < 20; round++) {
        for (let i = 0; i < MAX_CONCURRENT_STREAMS; i++) {
          buf.receiveChunk(round * 100 + i, 0, 2, byte(1));
        }
        now += TTL;
      }
      const { expired } = buf as unknown as { expired: Map<number, boolean> };
      expect(expired.size).toBe(64);
    });
  });
});
