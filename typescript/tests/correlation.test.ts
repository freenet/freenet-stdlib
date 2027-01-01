/**
 * Request/response correlation tests.
 *
 * The node does not guarantee that responses arrive in request order: each
 * contract operation is driven by its own task and publishes its result to the
 * per-client channel whenever it finishes (freenet-core
 * `operations/get/op_ctx_task.rs` `start_client_get` spawns a detached task;
 * results reach the socket writer through `result_router_tx` in completion
 * order). A slow GET issued first therefore resolves after a cached GET issued
 * second.
 *
 * These tests deliver responses out of order deliberately, so they pin the
 * client-side contract regardless of what the node happens to do today.
 */
import * as flatbuffers from "flatbuffers";
import base58 from "bs58";
import { Server } from "mock-socket";
import {
  ContractResponseType,
  ContractResponseT,
  HostResponseType,
  HostResponseT,
  PutResponseT,
  GetResponseT,
  UpdateResponseT,
  NotFoundT,
  SubscribeResponseT,
  UnsubscribeResponseT,
  ErrorT,
  StreamChunkT,
} from "../src/host-response";
import {
  ContractContainer,
  ContractKey,
  DelegateResponse,
  DisconnectRequest,
  GetRequest,
  GetResponse,
  HostError,
  FreenetWsApi,
  PutRequest,
  PutResponse,
  ResponseHandler,
  StateUpdate,
  SubscribeRequest,
  UnsubscribeRequest,
  UpdateData,
  UpdateRequest,
  UpdateResponse,
  WasmContractV1,
} from "../src";
import { ContractType } from "../src/common/contract-type";
import { ContractCodeT } from "../src/common/contract-code";
import { ContractKeyT } from "../src/common/contract-key";
import { ContractInstanceIdT } from "../src/common/contract-instance-id";
import { RelatedContractsT } from "../src/client-request/related-contracts";
import { UpdateDataType } from "../src/common/update-data-type";
import { ClientRequest } from "../src/client-request/client-request";
import { ClientRequestType } from "../src/client-request/client-request-type";
import { ContractRequestT } from "../src/client-request/contract-request";
import { ContractRequestType } from "../src/client-request/contract-request-type";
import { UnsubscribeT } from "../src/client-request/unsubscribe";

const WS_URL = "ws://localhost:1240/contract/command/";

/** Distinct, deterministic contract instance ids. */
const KEY_A = new Uint8Array(32).fill(0xa1);
const KEY_B = new Uint8Array(32).fill(0xb2);
const KEY_C = new Uint8Array(32).fill(0xc3);
const ENCODED_A = base58.encode(KEY_A);
const ENCODED_B = base58.encode(KEY_B);

function keyT(instance: Uint8Array): ContractKeyT {
  return new ContractKeyT(new ContractInstanceIdT(Array.from(instance)), []);
}

function contractResponse(
  type: ContractResponseType,
  response:
    | PutResponseT
    | GetResponseT
    | UpdateResponseT
    | NotFoundT
    | SubscribeResponseT
    | UnsubscribeResponseT
): ArrayBuffer {
  const contractResp = new ContractResponseT(type, response);
  const hostResp = new HostResponseT(
    HostResponseType.ContractResponse,
    contractResp
  );
  const fbb = new flatbuffers.Builder(512);
  fbb.finish(hostResp.pack(fbb));
  return new Uint8Array(fbb.asUint8Array()).buffer;
}

function errorResponse(msg: string): ArrayBuffer {
  const hostResp = new HostResponseT(HostResponseType.Error, new ErrorT(msg));
  const fbb = new flatbuffers.Builder(256);
  fbb.finish(hostResp.pack(fbb));
  return new Uint8Array(fbb.asUint8Array()).buffer;
}

function getResponseFor(instance: Uint8Array, state: number[]): ArrayBuffer {
  return contractResponse(
    ContractResponseType.GetResponse,
    new GetResponseT(keyT(instance), null, state)
  );
}

function putResponseFor(instance: Uint8Array): ArrayBuffer {
  return contractResponse(
    ContractResponseType.PutResponse,
    new PutResponseT(keyT(instance))
  );
}

function subscribeResponseFor(
  instance: Uint8Array,
  subscribed: boolean
): ArrayBuffer {
  return contractResponse(
    ContractResponseType.SubscribeResponse,
    new SubscribeResponseT(keyT(instance), subscribed)
  );
}

function unsubscribeResponseFor(
  instance: Uint8Array,
  wasSubscribed: boolean
): ArrayBuffer {
  return contractResponse(
    ContractResponseType.UnsubscribeResponse,
    new UnsubscribeResponseT(
      new ContractInstanceIdT(Array.from(instance)),
      wasSubscribed
    )
  );
}

function makeHandler(overrides: Partial<ResponseHandler> = {}): ResponseHandler {
  return {
    onContractPut: () => {},
    onContractGet: () => {},
    onContractUpdate: () => {},
    onContractUpdateNotification: () => {},
    onContractNotFound: () => {},
    onDelegateResponse: (_r: DelegateResponse) => {},
    onErr: (_e: HostError) => {},
    onOpen: () => {},
    ...overrides,
  };
}

/**
 * Builds a put whose container carries `containerKey`, defaulting to the key
 * the host will echo back. The two differ in the mismatch test below.
 */
function putRequestFor(containerKey: Uint8Array): PutRequest {
  const key = new ContractKey(containerKey);
  const contract = new WasmContractV1(new ContractCodeT([1], [1]), [1], key);
  const container = new ContractContainer(ContractType.WasmContractV1, contract);
  return new PutRequest(container, [1, 2, 3], new RelatedContractsT([]));
}

function updateRequestFor(instance: Uint8Array): UpdateRequest {
  return new UpdateRequest(
    new ContractKey(instance),
    new UpdateData(UpdateDataType.StateUpdate, new StateUpdate([1]))
  );
}

/** Lets the websocket handshake complete before the test drives the server. */
const settle = () => new Promise((r) => setTimeout(r, 100));

/** Resolves to `"pending"` when `p` has not settled within `ms`. */
async function statusOf<T>(
  p: Promise<T>,
  ms = 150
): Promise<"pending" | T | Error> {
  return Promise.race([
    p.then(
      (v) => v as T,
      (e) => e as Error
    ),
    new Promise<"pending">((r) => setTimeout(() => r("pending"), ms)),
  ]);
}

describe("request/response correlation", () => {
  let server: Server;
  let api: FreenetWsApi;

  beforeEach(() => {
    server = new Server(WS_URL);
  });

  afterEach(() => {
    server.clients().forEach((c) => c.close());
    server.close();
  });

  /** Connects an api that never auto-responds; each test drives the server. */
  async function connect(
    handler: ResponseHandler = makeHandler()
  ): Promise<FreenetWsApi> {
    api = new FreenetWsApi(new URL(WS_URL), handler);
    await settle();
    return api;
  }

  function send(data: ArrayBuffer): void {
    server.clients().forEach((c) => c.send(data));
  }

  test("out-of-order GetResponses resolve their own request, not the oldest", async () => {
    await connect();

    const getA = api.get(new GetRequest(new ContractKey(KEY_A), false));
    const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));

    // B was requested second but its driver task finishes first.
    send(getResponseFor(KEY_B, [0xbb]));
    send(getResponseFor(KEY_A, [0xaa]));

    const [a, b] = await Promise.all([getA, getB]);
    expect(a.key.encode()).toEqual(ENCODED_A);
    expect(a.state).toEqual([0xaa]);
    expect(b.key.encode()).toEqual(ENCODED_B);
    expect(b.state).toEqual([0xbb]);
  });

  test("out-of-order PutResponses resolve their own request", async () => {
    await connect();

    const putA = api.put(putRequestFor(KEY_A));
    const putB = api.put(putRequestFor(KEY_B));

    send(putResponseFor(KEY_B));
    send(putResponseFor(KEY_A));

    const [a, b] = await Promise.all([putA, putB]);
    expect(a.key.encode()).toEqual(ENCODED_A);
    expect(b.key.encode()).toEqual(ENCODED_B);
  });

  test("out-of-order UpdateResponses resolve their own request", async () => {
    await connect();

    const updA = api.update(updateRequestFor(KEY_A));
    const updB = api.update(updateRequestFor(KEY_B));

    send(
      contractResponse(
        ContractResponseType.UpdateResponse,
        new UpdateResponseT(keyT(KEY_B), [0xbb])
      )
    );
    send(
      contractResponse(
        ContractResponseType.UpdateResponse,
        new UpdateResponseT(keyT(KEY_A), [0xaa])
      )
    );

    const [a, b] = await Promise.all([updA, updB]);
    expect(a.key.encode()).toEqual(ENCODED_A);
    expect(a.summary).toEqual([0xaa]);
    expect(b.key.encode()).toEqual(ENCODED_B);
    expect(b.summary).toEqual([0xbb]);
  });

  test("NotFound rejects only the get for that contract", async () => {
    await connect();

    const getA = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));

    send(
      contractResponse(
        ContractResponseType.NotFound,
        new NotFoundT(new ContractInstanceIdT(Array.from(KEY_B)))
      )
    );

    await expect(getB).rejects.toThrow("Contract not found");
    expect(await statusOf(getA)).toEqual("pending");

    send(getResponseFor(KEY_A, [0xaa]));
    const a = (await getA) as GetResponse;
    expect(a.key.encode()).toEqual(ENCODED_A);
  });

  test("two concurrent gets for the same key both resolve", async () => {
    await connect();

    const first = api.get(new GetRequest(new ContractKey(KEY_A), false));
    const second = api.get(new GetRequest(new ContractKey(KEY_A), false));

    send(getResponseFor(KEY_A, [1]));
    send(getResponseFor(KEY_A, [2]));

    const [a, b] = await Promise.all([first, second]);
    expect(a.key.encode()).toEqual(ENCODED_A);
    expect(b.key.encode()).toEqual(ENCODED_A);
  });

  // Two concurrent requests for one contract are indistinguishable to the
  // client: the wire carries no request id, and freenet-core drops its internal
  // RequestId before `ClientEventsProxy::send`. So one answer has to settle all
  // of them. Leaving the extras queued is not a safe default — the node
  // coalesces byte-identical concurrent UPDATEs into a single transaction and
  // emits one result for both, so a per-response settle would strand the second
  // caller for the full REQUEST_TIMEOUT_MS.
  test("one GetResponse settles every pending get for that key", async () => {
    await connect();

    const first = api.get(new GetRequest(new ContractKey(KEY_A), false));
    const second = api.get(new GetRequest(new ContractKey(KEY_A), false));

    send(getResponseFor(KEY_A, [0xaa])); // one response, two waiters

    const [a, b] = await Promise.all([first, second]);
    expect(a.state).toEqual([0xaa]);
    expect(b.state).toEqual([0xaa]);
  });

  test("one error settles every pending request for that key", async () => {
    await connect();

    const first = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const second = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const other = api.get(new GetRequest(new ContractKey(KEY_B), false));

    send(errorResponse(`failed to get contract ${ENCODED_A}, reason: timeout`));

    for (const settled of [await first, await second]) {
      expect(settled).toBeInstanceOf(Error);
      expect((settled as Error).message).toMatch(/timeout/);
    }
    // Scoping still holds: the other contract is untouched.
    expect(await statusOf(other)).toEqual("pending");
  });

  test("one NotFound settles every pending get for that key", async () => {
    await connect();

    const first = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const second = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);

    send(
      contractResponse(
        ContractResponseType.NotFound,
        new NotFoundT(new ContractInstanceIdT(Array.from(KEY_A)))
      )
    );

    for (const settled of [await first, await second]) {
      expect(settled).toBeInstanceOf(Error);
      expect((settled as Error).message).toEqual("Contract not found");
    }
  });

  test("a response for an unknown key is ignored, not mis-delivered", async () => {
    let handlerCalls = 0;
    await connect(makeHandler({ onContractGet: () => (handlerCalls += 1) }));

    const getA = api.get(new GetRequest(new ContractKey(KEY_A), false));

    // A stray response for a contract nothing is waiting on.
    send(getResponseFor(KEY_C, [0xcc]));
    expect(await statusOf(getA)).toEqual("pending");

    send(getResponseFor(KEY_A, [0xaa]));
    const a = await getA;
    expect(a.key.encode()).toEqual(ENCODED_A);
    // The legacy callback API still sees both responses.
    expect(handlerCalls).toBe(2);
  });

  test("a request with no usable key fails at send, never reaching the queue", async () => {
    await connect();

    // Pins the assumption `takeMatching` relies on for having no fall-back tier
    // for uncorrelatable requests: `key` is `(required)` on Get, Update,
    // Subscribe and WasmContractV1, so flatbuffers refuses to pack a request
    // without one and `sendRequest` throws before anything is queued. If the
    // schema ever loses `required`, this goes green-to-red and the reader knows
    // the no-fall-back assumption needs revisiting.
    const keyless = api.update(
      new UpdateRequest(
        null,
        new UpdateData(UpdateDataType.StateUpdate, new StateUpdate([1]))
      )
    );
    // Asserting the reason, not merely that something threw: a bare
    // `.rejects.toThrow()` would stay green if the call started failing for an
    // unrelated cause, and the pin would quietly stop testing the schema.
    await expect(keyless).rejects.toThrow(/FlatBuffers: field \d+ must be set/);

    // Nothing was queued, so a later response for another contract is not
    // absorbed by a stranded entry.
    const getA = api.get(new GetRequest(new ContractKey(KEY_A), false));
    send(getResponseFor(KEY_A, [0xaa]));
    expect((await getA).state).toEqual([0xaa]);
  });

  test("a lone put still resolves when the host's key differs from the container's", async () => {
    await connect();

    // The node recomputes a put's key from code + parameters
    // (`ContractKey::from_params_and_code`), so the container key the client
    // supplied is advisory. With a single put in flight the answer is
    // unambiguous and must still be delivered.
    const put = api.put(putRequestFor(KEY_A));
    send(putResponseFor(KEY_C));

    const response = await put;
    expect(response.key.encode()).toEqual(base58.encode(KEY_C));
  });

  test("subscribe() resolves only once the host confirms", async () => {
    await connect();

    const sub = api.subscribe(new SubscribeRequest(new ContractKey(KEY_A)));
    expect(await statusOf(sub)).toEqual("pending");

    send(subscribeResponseFor(KEY_A, true));
    await expect(sub).resolves.toBeUndefined();
  });

  test("subscribe() rejects when the host refuses the subscription", async () => {
    await connect();

    const sub = api.subscribe(new SubscribeRequest(new ContractKey(KEY_A)));
    send(subscribeResponseFor(KEY_A, false));
    await expect(sub).rejects.toThrow(/not subscribed/i);
  });

  test("out-of-order SubscribeResponses resolve their own request", async () => {
    await connect();

    const subA = api.subscribe(new SubscribeRequest(new ContractKey(KEY_A)));
    const subB = api
      .subscribe(new SubscribeRequest(new ContractKey(KEY_B)))
      .catch((e: Error) => e);

    // B is refused, A succeeds, and B's answer arrives first.
    send(subscribeResponseFor(KEY_B, false));
    send(subscribeResponseFor(KEY_A, true));

    await expect(subA).resolves.toBeUndefined();
    expect(await subB).toBeInstanceOf(Error);
  });

  test("unsubscribe() resolves with was_subscribed, matched by contract", async () => {
    await connect();

    const unsubA = api.unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_A)));
    const unsubB = api.unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_B)));
    expect(await statusOf(unsubA)).toEqual("pending");

    // B answers first, and was not subscribed: still a success.
    send(unsubscribeResponseFor(KEY_B, false));
    expect(await statusOf(unsubA)).toEqual("pending");
    await expect(unsubB).resolves.toBe(false);

    send(unsubscribeResponseFor(KEY_A, true));
    await expect(unsubA).resolves.toBe(true);
  });

  test("unsubscribe() sends an Unsubscribe request for its contract", async () => {
    const sent: Uint8Array[] = [];
    server.on("connection", (socket) => {
      socket.on("message", (raw) => {
        sent.push(
          raw instanceof Uint8Array ? raw : new Uint8Array(raw as ArrayBuffer)
        );
      });
    });
    await connect();

    api.unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_A))).catch(() => {});
    await settle();

    expect(sent).toHaveLength(1);
    const req = ClientRequest.getRootAsClientRequest(
      new flatbuffers.ByteBuffer(sent[0])
    ).unpack();
    expect(req.clientRequestType).toEqual(ClientRequestType.ContractRequest);
    const contractReq = req.clientRequest as ContractRequestT;
    expect(contractReq.contractRequestType).toEqual(ContractRequestType.Unsubscribe);
    const unsub = contractReq.contractRequest as UnsubscribeT;
    expect(Uint8Array.from(unsub.key!.instance!.data)).toEqual(KEY_A);
  });

  test("UnsubscribeResponse triggers onUnsubscribeResponse", async () => {
    const seen: [string, boolean][] = [];
    await connect(
      makeHandler({
        onUnsubscribeResponse: (instanceId, wasSubscribed) => {
          seen.push([base58.encode(instanceId), wasSubscribed]);
        },
      })
    );

    send(unsubscribeResponseFor(KEY_A, true));
    send(unsubscribeResponseFor(KEY_B, false));
    await settle();

    expect(seen).toEqual([
      [ENCODED_A, true],
      [ENCODED_B, false],
    ]);
  });

  test("unsubscribe() rejects on an error naming its contract", async () => {
    await connect();

    const unsub = api
      .unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_A)))
      .catch((e: Error) => e);
    const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));

    send(errorResponse(`failed to unsubscribe from contract ${ENCODED_A}, reason: busy`));

    expect(await unsub).toBeInstanceOf(Error);
    expect(await statusOf(getB)).toEqual("pending");
  });

  // The errors a node predating Unsubscribe sends back. The first is
  // freenet-stdlib's `WsApiError::DeserError` Display around
  // `unknown_union_discriminant` (client_api.rs), which freenet-core sends as
  // the fbs error message; the second is freenet-core's catch-all arm for a
  // variant it decodes but does not handle. Neither can name the contract.
  for (const oldNodeError of [
    "Failed decoding message from client request: unknown ContractRequestType discriminant: 5",
    "unsupported contract operation: this node does not support the requested operation type",
  ]) {
    test(`an old node's unattributable error fails only the unsubscribe: ${oldNodeError}`, async () => {
      await connect();

      const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));
      const sub = api.subscribe(new SubscribeRequest(new ContractKey(KEY_C)));
      const unsubA = api
        .unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_A)))
        .catch((e: Error) => e);
      const unsubC = api
        .unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_C)))
        .catch((e: Error) => e);

      send(errorResponse(oldNodeError));

      expect(await unsubA).toBeInstanceOf(Error);
      expect(await statusOf(unsubC)).toEqual("pending");
      expect(await statusOf(getB)).toEqual("pending");
      expect(await statusOf(sub)).toEqual("pending");

      send(errorResponse(oldNodeError));
      expect(await unsubC).toBeInstanceOf(Error);
      expect(await statusOf(getB)).toEqual("pending");
    });
  }

  test("an error naming another contract is not taken for an old-node refusal", async () => {
    await connect();

    const getB = api
      .get(new GetRequest(new ContractKey(KEY_B), false))
      .catch((e: Error) => e);
    const unsubA = api.unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_A)));

    send(
      errorResponse(
        `unsupported contract operation for contract ${ENCODED_B}, reason: test`
      )
    );

    expect(await getB).toBeInstanceOf(Error);
    expect(await statusOf(unsubA)).toEqual("pending");
  });

  test("an unrelated unattributable error fails everything, unsubscribe included", async () => {
    await connect();

    const getB = api
      .get(new GetRequest(new ContractKey(KEY_B), false))
      .catch((e: Error) => e);
    const unsubA = api
      .unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_A)))
      .catch((e: Error) => e);
    send(errorResponse("connection-wide failure"));
    expect(await getB).toBeInstanceOf(Error);
    expect(await unsubA).toBeInstanceOf(Error);
  });

  test("an unattributable error with no unsubscribe pending still fails everything", async () => {
    await connect();

    const getB = api
      .get(new GetRequest(new ContractKey(KEY_B), false))
      .catch((e: Error) => e);
    send(errorResponse("connection-wide failure"));
    expect(await getB).toBeInstanceOf(Error);
  });

  test("an error naming one contract does not reject requests for others", async () => {
    await connect();

    const getA = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));

    // Mirrors freenet-stdlib's `ContractError::Get` Display, which renders the
    // key as base58 of the instance id.
    send(errorResponse(`failed to get contract ${ENCODED_B}, reason: timeout`));

    const b = await getB.catch((e: Error) => e);
    expect(b).toBeInstanceOf(Error);
    expect((b as Error).message).toMatch(/timeout/);
    expect(await statusOf(getA)).toEqual("pending");
  });

  test("a subscriber-limit error rejects only that subscribe", async () => {
    await connect();

    const subA = api
      .subscribe(new SubscribeRequest(new ContractKey(KEY_A)))
      .catch((e: Error) => e);
    const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));

    // freenet-core builds this error with a synthetic ContractKey whose code
    // hash is zeroed (`subscriber_limit_error` in
    // contract/executor/runtime.rs). Correlation keys on the instance id, which
    // is the real one, so the synthetic code hash does not defeat the match.
    send(
      errorResponse(
        `failed to subscribe for contract ${ENCODED_A}, reason: too many subscribers`
      )
    );

    const a = await subA;
    expect(a).toBeInstanceOf(Error);
    expect((a as Error).message).toMatch(/too many subscribers/);
    expect(await statusOf(getB)).toEqual("pending");
  });

  test("an error naming one contract fails every operation on it", async () => {
    await connect();

    // Pins the imprecision `rejectForError` documents as accepted: the host
    // says which contract failed, never which operation, so a get and an update
    // on that contract both fail. Locking it in means a future change cannot
    // quietly widen it past one contract.
    const getA = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const updA = api.update(updateRequestFor(KEY_A)).catch((e: Error) => e);
    const getB = api.get(new GetRequest(new ContractKey(KEY_B), false));

    send(errorResponse(`failed to get contract ${ENCODED_A}, reason: timeout`));

    for (const settled of [await getA, await updA]) {
      expect(settled).toBeInstanceOf(Error);
      expect((settled as Error).message).toMatch(/timeout/);
    }
    expect(await statusOf(getB)).toEqual("pending");
  });

  test("a key that is a base58 prefix of another is not mistaken for it", async () => {
    await connect();

    // Base58 renders each leading zero byte as a leading '1', so ids with a long
    // run of leading zeros give short '1'-heavy strings and one key's whole
    // encoding can be a literal prefix of another's. A raw substring test would
    // read the error below as naming SHORT and fail the wrong request.
    const short = new Uint8Array(32);
    short[31] = 1; // -> "1"*31 + "2"
    const long = new Uint8Array(32);
    long[31] = 58; // -> "1"*31 + "21"
    expect(base58.encode(long).startsWith(base58.encode(short))).toBe(true);

    // Queued first, so a substring match would find it before the real target.
    const getShort = api.get(new GetRequest(new ContractKey(short), false));
    const getLong = api
      .get(new GetRequest(new ContractKey(long), false))
      .catch((e: Error) => e);

    send(
      errorResponse(
        `failed to get contract ${base58.encode(long)}, reason: timeout`
      )
    );

    expect(await getLong).toBeInstanceOf(Error);
    expect(await statusOf(getShort)).toEqual("pending");
  });

  test("an error naming no known contract still fails every pending request", async () => {
    await connect();

    // Settled through `.catch` rather than left bare: if this assertion ever
    // fails, an un-awaited rejection would surface inside a later test's
    // teardown and report the failure against the wrong test.
    const getA = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const getB = api
      .get(new GetRequest(new ContractKey(KEY_B), false))
      .catch((e: Error) => e);

    send(errorResponse("internal node error"));

    for (const settled of [await getA, await getB]) {
      expect(settled).toBeInstanceOf(Error);
      expect((settled as Error).message).toEqual("internal node error");
    }
  });

  test("a connection-wide error also fences the lone-put fall-back", async () => {
    await connect();

    // Same hazard as the timeout path, reached without fake timers: put A is
    // failed by an untargeted error, the caller retries as put B, and A's late
    // answer must not be handed to B.
    const putA = api.put(putRequestFor(KEY_A)).catch((e: Error) => e);
    send(errorResponse("internal node error"));
    expect(await putA).toBeInstanceOf(Error);

    const putB = api.put(putRequestFor(KEY_B));
    send(putResponseFor(KEY_A)); // A's answer, arriving after A gave up
    expect(await statusOf(putB)).toEqual("pending");

    send(putResponseFor(KEY_B));
    expect((await putB).key.encode()).toEqual(ENCODED_B);
  });

  // The two tests above answer with the same key the departed put was queued
  // under. That is the easy half. The fall-back exists precisely because a put's
  // answer can arrive under a key the client never sent — the host recomputes it
  // — so the fence has to hold when the late answer bears an unfamiliar key too.
  // A fence that compared contract keys would pass the two above and fail these.
  test("a late answer under a recomputed key does not hijack the next put", async () => {
    await connect();

    const putA = api.put(putRequestFor(KEY_A)).catch((e: Error) => e);
    // Targeted error: A departs through the exact-match branch of
    // rejectForError, which is a third departure path.
    send(errorResponse(`put error for contract ${ENCODED_A}, reason: refused`));
    expect(await putA).toBeInstanceOf(Error);

    const putB = api.put(putRequestFor(KEY_B));
    // A's real answer, under the key the host computed — never a container key,
    // so nothing the client could have recorded from A's request would match it.
    send(putResponseFor(KEY_C));
    expect(await statusOf(putB)).toEqual("pending");
  });

  // Named for the mechanism it actually drives: this reaches the fence through
  // rejectAllPending, not through the timeout. The timeout path has its own test
  // in the "request timeout" block below.
  test("a connection-wide error fences a later recomputed-key answer", async () => {
    await connect();

    const putA = api.put(putRequestFor(KEY_A)).catch((e: Error) => e);
    send(errorResponse("internal node error"));
    expect(await putA).toBeInstanceOf(Error);

    const putB = api.put(putRequestFor(KEY_B));
    send(putResponseFor(KEY_C)); // divergent key, unrelated to either container
    expect(await statusOf(putB)).toEqual("pending");
  });

  test("connection close still rejects every pending request", async () => {
    await connect();

    const getA = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const sub = api
      .subscribe(new SubscribeRequest(new ContractKey(KEY_B)))
      .catch((e: Error) => e);
    const unsub = api
      .unsubscribe(new UnsubscribeRequest(new ContractKey(KEY_C)))
      .catch((e: Error) => e);

    server.clients().forEach((c) => c.close());

    expect(await getA).toBeInstanceOf(Error);
    expect(((await getA) as Error).message).toMatch(/Connection closed/);
    expect(await sub).toBeInstanceOf(Error);
    expect(await unsub).toBeInstanceOf(Error);
  });
});

/**
 * Drives the REQUEST_TIMEOUT_MS path, which nothing else in the suite exercises.
 *
 * mock-socket cannot complete a handshake under fake timers (the socket stays in
 * CONNECTING), so the connection is established on real timers first and the
 * clock is only faked around the timeout itself.
 */
describe("request timeout", () => {
  const TIMEOUT_WS_URL = "ws://localhost:1241/contract/command/";
  let server: Server;

  beforeEach(() => {
    server = new Server(TIMEOUT_WS_URL);
  });

  afterEach(() => {
    jest.useRealTimers();
    server.clients().forEach((c) => c.close());
    server.close();
  });

  test("a late answer to a timed-out put does not hijack the next put", async () => {
    const api = new FreenetWsApi(new URL(TIMEOUT_WS_URL), makeHandler());
    await settle();

    jest.useFakeTimers();
    // Queued under the fake clock, so its REQUEST_TIMEOUT_MS timer is fake too.
    const putA = api.put(putRequestFor(KEY_A)).catch((e: Error) => e);
    jest.advanceTimersByTime(31_000);
    const timedOut = await putA;
    expect(timedOut).toBeInstanceOf(Error);
    expect((timedOut as Error).message).toEqual("Request timeout");

    // The caller retries. B is now the sole pending put, which is exactly the
    // condition the lone-put fall-back keys on.
    const putB = api.put(putRequestFor(KEY_B));
    jest.useRealTimers();

    // A's answer finally arrives. Without the abandoned-key fence it has no
    // exact match, the queue holds exactly one put, and B resolves with A's
    // response — the mis-delivery this whole change exists to remove.
    server.clients().forEach((c) => c.send(putResponseFor(KEY_A)));
    expect(await statusOf(putB)).toEqual("pending");

    // B still gets its own answer.
    server.clients().forEach((c) => c.send(putResponseFor(KEY_B)));
    expect((await putB).key.encode()).toEqual(ENCODED_B);
  });
});

/**
 * The residual that key-based correlation cannot close, pinned as a KNOWN
 * LIMITATION rather than as desired behaviour.
 *
 * Two requests for the same contract key are identical on the wire — the key is
 * the only identifying field a `ContractResponse` carries — so a late answer to
 * a request the caller has already abandoned matches a retry for that key
 * exactly. Reported as issue 96.
 *
 * A client-side fence for this was attempted and withdrawn (PR 105). With no
 * request id, "drop the next response for this key" cannot tell the ghost's
 * answer from the retry's own, and dropping the retry's answer hangs it until
 * its own timeout — which mints another indistinguishable case, chaining
 * spurious timeouts against a contract the node is serving correctly. That is
 * worse than the mis-delivery it removes.
 *
 * These tests therefore assert what the SDK ACTUALLY DOES today. They are
 * expected to be inverted, not deleted, by the wire-level request id that fixes
 * this properly (issue 106).
 */
describe("known limitation: same-key requests are indistinguishable", () => {
  const RESIDUAL_WS_URL = "ws://localhost:1243/contract/command/";
  let server: Server;

  beforeEach(() => {
    server = new Server(RESIDUAL_WS_URL);
  });

  afterEach(() => {
    jest.useRealTimers();
    server.clients().forEach((c) => c.close());
    server.close();
  });

  async function connectResidual(): Promise<FreenetWsApi> {
    const api = new FreenetWsApi(new URL(RESIDUAL_WS_URL), makeHandler());
    await settle();
    return api;
  }

  test("a late answer to a timed-out get settles a retry for the same key", async () => {
    const api = await connectResidual();

    jest.useFakeTimers();
    const abandoned = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e) => e);
    jest.advanceTimersByTime(31_000);
    expect(((await abandoned) as Error).message).toEqual("Request timeout");

    // The node is still working on the abandoned request; nothing cancelled it.
    const retry = api.get(new GetRequest(new ContractKey(KEY_A), false));
    jest.useRealTimers();

    // The abandoned request's answer arrives. It matches the retry's key
    // exactly, and nothing on the wire distinguishes the two requests.
    server
      .clients()
      .forEach((c) => c.send(getResponseFor(KEY_A, [0x01])));

    // KNOWN LIMITATION: the retry settles with the abandoned request's answer.
    // Invert this assertion once responses carry a request id.
    expect((await retry).state).toEqual([0x01]);
  });

  test("a response for a DIFFERENT key never settles the wrong request", async () => {
    const api = await connectResidual();

    jest.useFakeTimers();
    const abandoned = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e) => e);
    jest.advanceTimersByTime(31_000);
    await abandoned;

    const other = api.get(new GetRequest(new ContractKey(KEY_B), false));
    jest.useRealTimers();

    // The bound that DOES hold: the abandoned request's answer cannot reach a
    // request for another contract. This is the half #94 fixed and the half
    // that carried the real user-visible harm.
    server
      .clients()
      .forEach((c) => c.send(getResponseFor(KEY_A, [0x01])));
    expect(await statusOf(other)).toEqual("pending");

    server
      .clients()
      .forEach((c) => c.send(getResponseFor(KEY_B, [0x02])));
    expect((await other).state).toEqual([0x02]);
  });
});

/**
 * Failures that used to spread past the one request, or the one connection,
 * they belonged to.
 */
describe("failure containment", () => {
  const CONTAIN_WS_URL = "ws://localhost:1244/contract/command/";
  let server: Server;
  let socketUrls: string[];
  let errorLog: jest.SpyInstance;

  beforeEach(() => {
    socketUrls = [];
    server = new Server(CONTAIN_WS_URL);
    server.on("connection", (socket) => socketUrls.push(socket.url));
    errorLog = jest.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(() => {
    jest.useRealTimers();
    errorLog.mockRestore();
    server.clients().forEach((c) => c.close());
    server.close();
  });

  async function connect(
    overrides: Partial<ResponseHandler> = {}
  ): Promise<FreenetWsApi> {
    const api = new FreenetWsApi(new URL(CONTAIN_WS_URL), makeHandler(overrides));
    await settle();
    return api;
  }

  function send(data: ArrayBuffer): void {
    server.clients().forEach((c) => c.send(data));
  }

  /** Puts KEY_A and lets it reach REQUEST_TIMEOUT_MS unanswered. */
  async function timeOutPutA(api: FreenetWsApi): Promise<void> {
    jest.useFakeTimers();
    const abandoned = api.put(putRequestFor(KEY_A)).catch((e: Error) => e);
    jest.advanceTimersByTime(31_000);
    expect(((await abandoned) as Error).message).toEqual("Request timeout");
    jest.useRealTimers();
  }

  test("reconnecting with the same URL object sends each parameter once", async () => {
    const url = new URL(CONTAIN_WS_URL);
    new FreenetWsApi(url, makeHandler(), "first");
    new FreenetWsApi(url, makeHandler(), "second");
    await settle();

    // The node rejects a repeated query parameter with HTTP 400.
    expect(url.href).toEqual(CONTAIN_WS_URL);
    const params = socketUrls.map((u) => new URL(u).searchParams);
    expect(params.map((p) => p.getAll("authToken"))).toEqual([
      ["first"],
      ["second"],
    ]);
    expect(params.map((p) => p.getAll("encodingProtocol"))).toEqual([
      ["flatbuffers"],
      ["flatbuffers"],
    ]);
  });

  test("parameters already in the caller's URL are replaced, not repeated", async () => {
    const url = new URL(CONTAIN_WS_URL);
    url.searchParams.set("authToken", "stale");
    url.searchParams.set("encodingProtocol", "native");
    url.searchParams.set("other", "kept");
    new FreenetWsApi(url, makeHandler(), "fresh");
    await settle();

    const params = new URL(socketUrls[0]).searchParams;
    expect(params.getAll("authToken")).toEqual(["fresh"]);
    expect(params.getAll("encodingProtocol")).toEqual(["flatbuffers"]);
    expect(params.getAll("other")).toEqual(["kept"]);
  });

  test("a late error for a timed-out request leaves other requests alone", async () => {
    const onErr = jest.fn();
    const api = await connect({ onErr });
    await timeOutPutA(api);

    const putB = api.put(putRequestFor(KEY_B));
    const late = `put error for contract ${ENCODED_A}, reason: timeout`;
    send(errorResponse(late));

    expect(await statusOf(putB)).toEqual("pending");
    expect(onErr).toHaveBeenCalledWith({ cause: late }); // still reported
    send(putResponseFor(KEY_B));
    expect((await putB).key.encode()).toEqual(ENCODED_B);
  });

  test("a second error for same-key requests leaves other requests alone", async () => {
    const api = await connect();
    const updates = [1, 2].map(() =>
      api.update(updateRequestFor(KEY_A)).catch((e: Error) => e)
    );
    const putB = api.put(putRequestFor(KEY_B));

    const refusal = `update error for contract ${ENCODED_A}, reason: refused`;
    send(errorResponse(refusal)); // settles both updates
    for (const u of updates) expect(await u).toBeInstanceOf(Error);
    send(errorResponse(refusal)); // the second update's own answer

    expect(await statusOf(putB)).toEqual("pending");
  });

  test("an error naming no contract fails everything even after a timeout", async () => {
    const api = await connect();
    await timeOutPutA(api);

    const putB = api.put(putRequestFor(KEY_B)).catch((e: Error) => e);
    send(errorResponse("internal node error"));
    expect(((await putB) as Error).message).toEqual("internal node error");
  });

  test("an error naming a contract never requested fails everything", async () => {
    const api = await connect();

    // The host recomputes a put's key, so this may well be about put B.
    const putB = api.put(putRequestFor(KEY_B)).catch((e: Error) => e);
    send(errorResponse(`put error for contract ${ENCODED_A}, reason: refused`));
    expect(await putB).toBeInstanceOf(Error);
  });

  // `ContractError::MissingRelated` names the dependency, not the contract whose
  // put or update failed, so neither a settled nor a pending request for the
  // dependency may claim the error.
  const missingA =
    `error while executing operation in the network: UPDATE failed: ` +
    `missing related contract: ${ENCODED_A}`;

  test("a missing dependency requested earlier still fails the update", async () => {
    const api = await connect();
    const getA = api.get(new GetRequest(new ContractKey(KEY_A), false));
    send(getResponseFor(KEY_A, [1]));
    await getA;

    const updateB = api.update(updateRequestFor(KEY_B)).catch((e: Error) => e);
    send(errorResponse(missingA));
    expect(((await statusOf(updateB)) as Error).message).toEqual(missingA);
  });

  test("a missing dependency still being fetched does not hide the failure", async () => {
    const api = await connect();
    const getA = api
      .get(new GetRequest(new ContractKey(KEY_A), false))
      .catch((e: Error) => e);
    const putB = api.put(putRequestFor(KEY_B)).catch((e: Error) => e);
    send(errorResponse(missingA));
    expect(((await statusOf(putB)) as Error).message).toEqual(missingA);
    expect(await statusOf(getA)).toBeInstanceOf(Error);
  });

  test("an error naming both contract and dependency fails only the contract", async () => {
    const api = await connect();
    const getA = api.get(new GetRequest(new ContractKey(KEY_A), false));
    const updateB = api.update(updateRequestFor(KEY_B)).catch((e: Error) => e);
    send(
      errorResponse(
        `update error for contract ${ENCODED_B}, reason: missing related contract: ${ENCODED_A}`
      )
    );
    expect(await statusOf(updateB)).toBeInstanceOf(Error);
    expect(await statusOf(getA)).toEqual("pending");
    send(getResponseFor(KEY_A, [1]));
    await getA;
  });

  test("only the most recently requested contracts are remembered", async () => {
    const api = await connect();
    for (const key of [KEY_A, KEY_B, KEY_A]) {
      const get = api.get(new GetRequest(new ContractKey(key), false));
      send(getResponseFor(key, [1]));
      await get;
    }
    // With A, one more than the 1024 kept: B, now the oldest, is forgotten.
    const others = Array.from({ length: 1023 }, (_, i) => {
      const id = new Uint8Array(32).fill(1);
      id.set([i >> 8, i & 0xff]);
      return api
        .get(new GetRequest(new ContractKey(id), false))
        .catch((e: Error) => e);
    });

    send(errorResponse(`failed to get contract ${ENCODED_A}, reason: late`));
    expect(await statusOf(Promise.race(others))).toEqual("pending");

    send(errorResponse(`failed to get contract ${ENCODED_B}, reason: late`));
    for (const o of await Promise.all(others)) expect(o).toBeInstanceOf(Error);
  });

  test("one answered put leaves the lone-put fall-back in place", async () => {
    const api = await connect();
    const putA = api.put(putRequestFor(KEY_A));
    send(putResponseFor(KEY_A));
    await putA;

    const putB = api.put(putRequestFor(KEY_B));
    send(putResponseFor(KEY_C)); // the host computed another key for B
    expect((await putB).key.encode()).toEqual(base58.encode(KEY_C));
  });

  test("the second answer to two same-key puts does not settle another put", async () => {
    const api = await connect();

    const first = api.put(putRequestFor(KEY_A));
    const second = api.put(putRequestFor(KEY_A));
    const putB = api.put(putRequestFor(KEY_B));

    send(putResponseFor(KEY_A)); // settles both
    await Promise.all([first, second]);
    send(putResponseFor(KEY_A)); // B is now the only put in flight

    expect(await statusOf(putB)).toEqual("pending");
    send(putResponseFor(KEY_B));
    expect((await putB).key.encode()).toEqual(ENCODED_B);
  });

  test("a handler callback that throws does not strand the request", async () => {
    const boom = () => {
      throw new Error("handler bug");
    };
    const api = await connect({
      onContractPut: boom,
      onContractGet: boom,
      onContractUpdate: boom,
      onContractNotFound: boom,
      onSubscribeResponse: boom,
      onUnsubscribeResponse: boom,
      onErr: boom,
    });
    const key = new ContractKey(KEY_A);

    const put = api.put(putRequestFor(KEY_A));
    send(putResponseFor(KEY_A));
    expect(((await statusOf(put)) as PutResponse).key.encode()).toEqual(ENCODED_A);

    const get = api.get(new GetRequest(key, false));
    send(getResponseFor(KEY_A, [1]));
    expect(((await statusOf(get)) as GetResponse).state).toEqual([1]);

    const update = api.update(updateRequestFor(KEY_A));
    send(
      contractResponse(
        ContractResponseType.UpdateResponse,
        new UpdateResponseT(keyT(KEY_A), [1])
      )
    );
    expect(((await statusOf(update)) as UpdateResponse).summary).toEqual([1]);

    const missing = api.get(new GetRequest(key, false));
    send(
      contractResponse(
        ContractResponseType.NotFound,
        new NotFoundT(new ContractInstanceIdT(Array.from(KEY_A)))
      )
    );
    expect(await statusOf(missing)).toBeInstanceOf(Error);

    const subscribe = api.subscribe(new SubscribeRequest(key));
    send(subscribeResponseFor(KEY_A, true));
    expect(await statusOf(subscribe)).toBeUndefined();

    const unsubscribe = api.unsubscribe(new UnsubscribeRequest(key));
    send(unsubscribeResponseFor(KEY_A, true));
    expect(await statusOf(unsubscribe)).toEqual(true);

    const failed = api.get(new GetRequest(key, false));
    send(errorResponse(`failed to get contract ${ENCODED_A}, reason: x`));
    expect(await statusOf(failed)).toBeInstanceOf(Error);

    expect(errorLog).toHaveBeenCalledTimes(7);
  });

  test("a callback exception still reaches the browser's error handlers", async () => {
    const bug = new Error("handler bug");
    const reportError = jest.fn();
    (globalThis as any).reportError = reportError;
    try {
      await connect({
        onOpen: () => {
          throw bug;
        },
      });
    } finally {
      delete (globalThis as any).reportError;
    }
    expect(reportError).toHaveBeenCalledWith(bug);
  });

  test("a callback that throws on a chunked response is not a stream error", async () => {
    const onErr = jest.fn();
    const api = await connect({
      onErr,
      onContractGet: () => {
        throw new Error("handler bug");
      },
    });

    const get = api.get(new GetRequest(new ContractKey(KEY_A), false));
    const whole = Array.from(new Uint8Array(getResponseFor(KEY_A, [7])));
    const chunk = new HostResponseT(
      HostResponseType.StreamChunk,
      new StreamChunkT(1, 0, 1, whole)
    );
    const fbb = new flatbuffers.Builder(1024);
    fbb.finish(chunk.pack(fbb));
    send(new Uint8Array(fbb.asUint8Array()).buffer);

    expect(((await statusOf(get)) as GetResponse).state).toEqual([7]);
    expect(onErr).not.toHaveBeenCalled();
  });

  test("a request on a closing or closed socket rejects at once", async () => {
    const api = await connect();
    const ws = (api as any).ws as WebSocket;
    // Browsers and the `ws` package both drop such a send without throwing;
    // mock-socket throws, so it is replaced to match them.
    const sent = jest.spyOn(ws, "send").mockImplementation(() => {});
    const attempt = () =>
      statusOf(api.get(new GetRequest(new ContractKey(KEY_A), false)));

    ws.close();
    expect(ws.readyState).toBe(2);
    expect(((await attempt()) as Error).message).toMatch(/request not sent/);

    await settle();
    expect(ws.readyState).toBe(3);
    expect(((await attempt()) as Error).message).toMatch(/request not sent/);

    // Nothing left to disconnect from, so this is not a failure.
    await api.disconnect(new DisconnectRequest("bye"));
    expect(sent).not.toHaveBeenCalled();
  });
});
