"""One simulated LLMMS+ peer of the demo.

Peers talk to each other with Kademlia over UDP. A person talks to any one of them
over HTTP and acts as that peer.

Real: Kademlia, the provider records and their states, the pings, the answers from Ollama.
Simulated: which peer holds which model, and each peer's memory and speed. All peers
share one machine, one GPU and one Ollama. Layer placement is only planned, not run.

All peer logic is in this file. LLMMS Select is the exception: the demo runs it once
(llmms_select/select_service.py) and peers call it. web/ holds two pages that only show results.
"""
import argparse
import asyncio
import hashlib
import json
import random
import re
import time
from contextlib import asynccontextmanager
from dataclasses import dataclass
from pathlib import Path

import httpx
import uvicorn
from fastapi import FastAPI, HTTPException
from fastapi.responses import FileResponse, StreamingResponse
from pydantic import BaseModel, Field
from kademlia.network import Server
from kademlia.node import Node as Contact
from kademlia.protocol import KademliaProtocol
from kademlia.routing import KBucket, RoutingTable

HERE = Path(__file__).resolve().parent
HTTP_BASE, DHT_BASE, MAX_PEERS = 8080, 8468, 100     # peer n: HTTP 8080+n, UDP 8468+n
TTL, REFRESH = 180, 45
KSIZE, ALPHA = 2, 1           # replicas of a record; peers asked per round, so a round is one hop
BUCKET = 1                  # contacts kept per distance range: few neighbours, so a search takes several rounds
RANGES = 7                  # parts of the ID space a joining peer searches: enough for 100 peers
ATTEMPTS = 3                                          # holders of one model to try
FIRST_WORD = 60                                       # seconds a ranked model may stay silent before the next one is tried
FALLBACK = 'gemma4:12b'                               # asked directly, without Select and Lookup, when they found no answer
IN_TOKENS, OUT_TOKENS = 256, 256                      # longest call a placement is planned for
STATES = ('READY', 'SEEDER', 'BUSY')


def sha1(text):
    return hashlib.sha1(text.encode()).digest()


def merge(old, new):
    """Provider records of one model: {peer number: [expires, state, memory GB, speed]}.
    Every replica keeps the newest record of each peer instead of replacing the whole list."""
    now, result = time.time(), {}
    for raw in (old, new):
        try:
            for peer, record in json.loads(raw or '{}').items():
                if (now < record[0] <= now + TTL + 15 and 1 <= int(peer) <= MAX_PEERS
                        and record[0] > result.get(peer, [0])[0]):
                    result[peer] = record
        except (ValueError, TypeError, KeyError, IndexError, AttributeError):
            continue
    return json.dumps(result, separators=(',', ':'))


def contact_with(router, node_id):
    return next((c for bucket in router.buckets for c in bucket.get_nodes() if c.id == node_id), None)


class NeighbourTable(RoutingTable):
    """A small routing table: BUCKET contacts per distance range, and only the range holding the
    peer's own ID is split. Records still go to the KSIZE closest peers."""
    def flush(self):
        self.buckets = [KBucket(0, 2 ** 160, BUCKET)]
        self.met = set()

    def is_new_node(self, node):          # one there was no room for is not new the next time
        return node.id not in self.met

    def add_contact(self, node):
        self.met.add(node.id)
        index = self.get_bucket_for(node)
        bucket = self.buckets[index]
        if not bucket.add_node(node) and bucket.has_in_range(self.node):
            self.split_bucket(index)
            self.add_contact(node)

    def remove_contact(self, node):
        self.met.discard(node.id)
        super().remove_contact(node)

    def find_neighbors(self, node, k=None, exclude=None):
        near = (c for bucket in self.buckets for c in bucket.get_nodes()
                if c.id != node.id and not (exclude and c.same_home_as(exclude)))
        return sorted(near, key=node.distance_to)[:k or self.ksize]


class ProviderProtocol(KademliaProtocol):
    def __init__(self, source_node, storage, ksize):
        super().__init__(source_node, storage, ksize)
        self.router = NeighbourTable(self, ksize, source_node)

    def rpc_find_node(self, sender, nodeid, key):
        # The library leaves the target itself out of the answer; a search for a peer needs it.
        found = super().rpc_find_node(sender, nodeid, key)
        wanted = contact_with(self.router, key)
        if wanted and key != nodeid:
            found = [tuple(wanted), *found][:self.router.ksize]
        return found

    def rpc_find_value(self, sender, nodeid, key):
        # Only expired records left is the same as none: point closer, or the search ends here.
        if merge(self.storage.get(key), None) == '{}':
            return self.rpc_find_node(sender, nodeid, key)
        return super().rpc_find_value(sender, nodeid, key)

    def rpc_store(self, sender, nodeid, key, value):
        return super().rpc_store(sender, nodeid, key, merge(self.storage.get(key), value))


class ProviderServer(Server):
    protocol_class = ProviderProtocol


def assign(names, number, each):
    """Which models peer `number` holds: the same on every peer, from the same Ollama list.
    One in turn, so that every model has holders, the others at random with a fixed seed."""
    if not names:
        return []
    first = names[(number - 1) % len(names)]
    rest = [n for n in names if n != first]
    return [first] + random.Random(f'llmms-models-{number}').sample(rest, min(each - 1, len(rest)))


# ===================================================================== placement
# Dynamic programming over contiguous layer ranges, informed by HexGen (the CPU part of
# the Python node's planner). Fed with pretend memory and speed; only the plan is shown.
@dataclass(frozen=True)
class Costs:
    layers: int
    hidden: int
    layer_bytes: int          # weights of one layer
    kv_bytes_per_token: int   # KV cache of one layer, one token
    ends_bytes: int           # extra weights held by the first and last stage
    prefill: tuple            # (a, b): seconds per layer = a + b * input tokens
    decode: tuple             # (a, b): seconds per layer = a + b * context tokens
    embed_s: float
    head_s: float


@dataclass(frozen=True)
class Hardware:
    slowdown: float
    memory: int


def stage_seconds(c, hw, start, end, s_in, s_out):
    """Seconds for layers start..end-1, or None if they do not fit in memory."""
    n = end - start
    ends = (c.ends_bytes if start == 0 else 0) + (c.ends_bytes if end == c.layers else 0)
    if n * (c.layer_bytes + (s_in + s_out) * c.kv_bytes_per_token) + ends > hw.memory:
        return None
    pre = n * (c.prefill[0] + c.prefill[1] * s_in)
    dec = (s_out - 1) * n * (c.decode[0] + c.decode[1] * (s_in + s_out / 2))
    work = (c.embed_s if start == 0 else 0) + (c.head_s if end == c.layers else 0)
    return hw.slowdown * (pre + dec + s_out * work)


def best_plan(c, peers, links, s_in, s_out):
    """(seconds, [(peer, start, end), ...]): the fastest plan over distinct peers, or None."""
    def send(link, nbytes):
        return link[0] + nbytes / link[1]
    states, done = {}, None   # (covered, used peers, last peer) -> (seconds, plan)
    for covered in range(c.layers):
        if covered == 0:
            frontier = [(0.0, frozenset(), None, [])]
        else:
            frontier = [(v[0], k[1], k[2], v[1]) for k, v in states.items() if k[0] == covered]
        for cost, used, last, plan in frontier:
            if done is not None and cost >= done[0]:
                continue
            for name, hw in peers.items():
                if name in used:
                    continue
                if last is None:
                    first = links['client', name]
                    entry = send(first, s_in * 4) + (s_out - 1) * send(first, 4)
                else:
                    hop = links[last, name]
                    entry = send(hop, s_in * c.hidden * 4) + (s_out - 1) * send(hop, c.hidden * 4)
                for end in range(covered + 1, c.layers + 1):
                    run = stage_seconds(c, hw, covered, end, s_in, s_out)
                    if run is None:
                        break
                    new = cost + entry + run
                    if done is not None and new >= done[0]:
                        break
                    grown = plan + [(name, covered, end)]
                    if end == c.layers:
                        full = new + s_out * send(links[name, 'client'], 4)
                        if done is None or full < done[0]:
                            done = (full, grown)
                        continue
                    key = (end, used | {name}, name)
                    if key not in states or new < states[key][0]:
                        states[key] = (new, grown)
    return done


class Message(BaseModel):
    role: str = Field(max_length=20)
    content: str = ''
    images: list[str] | None = None                               # base64, for models that see
    tool_calls: list[dict] | None = None
    tool_name: str | None = None


class Question(BaseModel):
    prompt: str = Field(min_length=1)
    history: list[Message] = []                                   # earlier turns: for the model, not for Select
    images: list[str] | None = None                               # pictures sent with this question
    tools: list[dict] | None = None                               # tools the model may call


class Ask(Question):
    model: str = Field(max_length=200)
    peer: int = Field(ge=1, le=MAX_PEERS)


class Chat(BaseModel):
    model: str = Field(max_length=200)
    messages: list[Message] = Field(min_length=1)
    tools: list[dict] | None = None
    stream: bool = False                                          # lines as the model writes, not one answer at the end


# ===================================================================== the peer
class Peer:
    def __init__(self, args):
        self.args, self.number = args, args.peer
        self.url = f'http://127.0.0.1:{HTTP_BASE + self.number}'
        self.id = sha1(f'llmms-peer-{self.number}')
        self.dht = ProviderServer(ksize=KSIZE, alpha=ALPHA, node_id=self.id)
        self.http = httpx.AsyncClient(timeout=300, trust_env=False)
        self.lock = asyncio.Lock()
        self.models = {}            # name -> {digest, size}: the models this peer holds
        self.catalogue = {}         # every model Ollama has
        self.running = (0.0, set())
        self.shapes = {}
        self.abilities = {}         # name -> what Ollama says the model can do
        self.tasks = set()
        pretend = random.Random(f'llmms-hardware-{self.number}')
        self.memory_gb = pretend.choice([4, 6, 8, 12, 16])
        self.speed = pretend.choice([1, 2, 4])    # 1 = fastest

    # ---------------------------------------------------------------- Ollama
    async def ollama(self, path, body=None, timeout=10):
        url = self.args.ollama + path
        r = await (self.http.get(url, timeout=timeout) if body is None
                   else self.http.post(url, json=body, timeout=timeout))
        r.raise_for_status()
        return r.json()

    async def inventory(self):
        tags = (await self.ollama('/api/tags'))['models']
        self.catalogue = {m['name']: {'digest': m['digest'], 'size': m['size']}
                          for m in tags if 'embed' not in m['name']}
        held = assign(sorted(self.catalogue), self.number, self.args.models_per_peer)
        self.models = {name: self.catalogue[name] for name in held}

    async def in_memory(self):
        when, names = self.running
        if time.monotonic() - when > 2:
            try:
                names = {m['name'] for m in (await self.ollama('/api/ps', timeout=5))['models']}
            except httpx.HTTPError:
                names = set()
            self.running = (time.monotonic(), names)
        return names

    async def state(self, model):
        """This peer's state for a model. All peers share one Ollama, so a model it has in
        memory is loaded, and READY, for every peer that holds it."""
        if model not in self.models:
            return 'ABSENT'
        if self.lock.locked():
            return 'BUSY'
        return 'READY' if model in await self.in_memory() else 'SEEDER'

    def model_key(self, model):
        """id(m): a hash of the model's name and exact version, in the peers' key space."""
        info = self.catalogue.get(model)
        if info is None:
            raise HTTPException(404, 'Unknown model')
        return sha1(f'llmms:{model}@{info["digest"]}')

    # ---------------------------------------------------------------- Kademlia
    def number_of(self, contact):
        return contact.port - DHT_BASE

    def describe(self, contact, target):
        distance = contact.long_id ^ int.from_bytes(target, 'big')
        return {'peer': self.number_of(contact), 'id': contact.id.hex(), 'distance_bits': distance.bit_length()}

    async def lookup(self, target, got=None):
        """Kademlia's iterative lookup over UDP, recording every round.
        FIND_NODE; or, when `got` is a list, FIND_VALUE: it ends with the first round in which
        a peer returns the value, and `got` receives (contact, records) from that round."""
        protocol, goal = self.dht.protocol, Contact(target)
        known = {c.id: c for c in protocol.router.find_neighbors(goal, k=KSIZE)}
        if wanted := contact_with(protocol.router, target):
            known[wanted.id] = wanted
        asked, dead, rounds = set(), set(), []

        def closest():
            alive = (c for c in known.values() if c.id not in dead)
            return sorted(alive, key=goal.distance_to)[:KSIZE]

        while len(rounds) < 20:
            batch = [c for c in closest() if c.id not in asked][:ALPHA]
            if not batch:
                break
            ask = protocol.call_find_node if got is None else protocol.call_find_value
            replies = await asyncio.gather(*(ask(c, goal) for c in batch))
            step = []
            for contact, (answered, found) in zip(batch, replies):
                asked.add(contact.id)
                if not answered:
                    dead.add(contact.id)
                    step.append({**self.describe(contact, target), 'answered': False, 'returned': 0, 'new': []})
                    continue
                if got is not None and isinstance(found, dict):          # this peer has the value
                    records = json.loads(merge(None, found.get('value')))
                    if records:
                        got.append((contact, records))
                    step.append({**self.describe(contact, target), 'answered': True, 'returned': 0, 'new': [],
                                 'value': bool(records)})
                    continue
                new = []
                for node_id, ip, port in found or []:
                    if node_id != self.id and node_id not in known:
                        known[node_id] = Contact(node_id, ip, port)
                        new.append(port - DHT_BASE)
                step.append({**self.describe(contact, target), 'answered': True,
                             'returned': len(found or []), 'new': sorted(new)})
            rounds.append(step)
            if got:
                break
        return closest(), rounds

    async def rejoin(self):
        """Forget every neighbour and join again from one known address, as a new peer does."""
        seed = 1 if self.number != 1 else 2
        self.dht.protocol.router.flush()
        known = Contact(sha1(f'llmms-peer-{seed}'), '127.0.0.1', DHT_BASE + seed)
        await self.dht.protocol.call_find_node(known, Contact(self.id))
        return {'seed': seed, 'rounds': await self.learn(), 'ranges': RANGES}

    async def learn(self):
        """Kademlia's join: search for itself, which finds the neighbours, then once in each farther
        part of the ID space. Returns the rounds of the first search."""
        _, rounds = await self.lookup(self.id)
        own = int.from_bytes(self.id, 'big')
        for bit in range(RANGES):
            await self.lookup((own ^ 1 << 159 - bit).to_bytes(20, 'big'))
        return rounds

    async def providers(self, key):
        """FIND_VALUE: who provides the model with this key."""
        goal, protocol = Contact(key), self.dht.protocol
        own = json.loads(merge(self.dht.storage.get(key), None))
        if own:                         # this peer stores the list itself: nobody has to be asked
            near = protocol.router.find_neighbors(goal, k=KSIZE)
            return own, [], [self.describe(c, key) for c in near], [self.number]
        got = []
        near, rounds = await self.lookup(key, got)
        merged = None
        for _, records in got:
            merged = merge(merged, json.dumps(records))
        records = json.loads(merged or '{}')       # not cached on the way, so the next search takes its hops too
        return records, rounds, [self.describe(c, key) for c in near], sorted(self.number_of(c) for c, _ in got)

    async def publish(self, model):
        """STORE this peer's record for a model on the k closest peers to id(m)."""
        key = self.model_key(model)
        value = json.dumps({str(self.number): [time.time() + TTL, await self.state(model),
                                               self.memory_gb, self.speed]})
        near, _ = await self.lookup(key)
        protocol = self.dht.protocol
        goal = Contact(key)
        if len(near) < KSIZE or Contact(self.id).distance_to(goal) < near[-1].distance_to(goal):
            self.dht.storage[key] = merge(self.dht.storage.get(key), value)
        await asyncio.gather(*(protocol.call_store(c, key, value) for c in near))

    async def advertise(self, models=None):
        for model in list(models or self.models):
            await self.publish(model)

    def later(self, coroutine):
        task = asyncio.create_task(coroutine)
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    async def maintenance(self):
        await asyncio.sleep(random.uniform(2, 8))
        while True:
            try:
                if self.args.bootstrap and not self.dht.bootstrappable_neighbors():
                    await self.dht.bootstrap(self.args.bootstrap)
                await self.inventory()
                await self.learn()
                await self.advertise()
            except Exception as e:                      # keep the peer alive; try again later
                print('maintenance:', repr(e), flush=True)
            await asyncio.sleep(REFRESH + random.uniform(0, 10))

    # ---------------------------------------------------------------- what the page asks
    async def me(self):
        return {'peer': self.number, 'id': self.id.hex(), 'memory_gb': self.memory_gb, 'speed': self.speed,
                'k': KSIZE, 'alpha': ALPHA, 'bucket_size': BUCKET,
                'models': [{'model': m, 'state': await self.state(m), 'key': self.model_key(m).hex()}
                           for m in self.models]}

    async def peers(self):
        router, own = self.dht.protocol.router, int.from_bytes(self.id, 'big')
        contacts = []
        for index, bucket in enumerate(router.buckets):       # the k-buckets, in ID order
            low, high = (format(min(edge, 2 ** 160 - 1), '0160b') for edge in bucket.range)
            prefix = low[:next((i for i in range(160) if low[i] != high[i]), 160)]    # bits all its IDs share
            contacts += [{'peer': self.number_of(c), 'id': c.id.hex(), 'distance_bits': (c.long_id ^ own).bit_length(),
                          'bucket': index, 'prefix': prefix} for c in bucket.get_nodes()]
        return {**await self.me(), 'contacts': sorted(contacts, key=lambda c: (c['distance_bits'], c['peer']))}

    async def find(self, target: str):
        """Search for any 160-bit target, or for peer<n>."""
        named = re.fullmatch(r'peer(\d{1,3})', target)
        if named:
            key = sha1(f'llmms-peer-{int(named[1])}')
        elif re.fullmatch(r'[0-9a-fA-F]{40}', target):
            key = bytes.fromhex(target)
        else:
            key = sha1(target[:200])
        near, rounds = await self.lookup(key)
        return {'target': key.hex(), 'rounds': rounds, 'closest': [self.describe(c, key) for c in near]}

    async def select(self, prompt):
        """LLMMS Select, asked of the one service the demo server runs (llmms_select/select_service.py)."""
        try:
            r = await self.http.post(self.args.select + '/select', json={'prompt': prompt[-4000:]}, timeout=60)   # Select takes 4000 characters: the end of a long text
            r.raise_for_status()
        except httpx.HTTPError as e:
            raise HTTPException(503, 'Select is not running') from e
        return r.json()

    async def can(self, model):
        """'tools', 'vision' and so on, as Ollama reports them."""
        if model not in self.abilities:
            self.abilities[model] = (await self.ollama('/api/show', {'model': model}, timeout=20)).get('capabilities', [])
        return self.abilities[model]

    async def pipeline(self, prompt, history=(), images=None, tools=None):
        """The whole query, one event per finished step, and the text as it is written. When Select
        or Lookup lead to no answer, FALLBACK is asked directly."""
        answered = shown = False
        try:
            try:
                async for event in self.ranked(prompt, history, images, tools):
                    shown = shown or event['step'] == 'delta'
                    answered = answered or event['step'] == 'answer'
                    yield event
            except HTTPException as e:
                if shown:                           # the text is on the page: no other model writes below it
                    raise
                yield {'step': 'failed', 'model': 'Select and Lookup', 'text': str(e.detail)}
            if not answered:
                yield {'step': 'working', 'text': f'Asking {FALLBACK}…'}
                async for event in self.fallback(prompt, history, images, tools):
                    yield event
        except HTTPException as e:
            yield {'step': 'error', 'text': str(e.detail)}
        except Exception as e:                      # shown on the page instead of a cut stream
            print('query:', repr(e), flush=True)
            yield {'step': 'error', 'text': f'{type(e).__name__}: {e}'[:300]}
        yield {'step': 'done'}

    async def ranked(self, prompt, history, images, tools):
        """Select, Lookup for up to three models (Phases 1 to 4), and the answer from the best
        model that has a working endpoint. Ends without an answer when none had."""
        yield {'step': 'working', 'text': 'Select is reading the question…'}
        chosen = await self.select(prompt)
        yield {'step': 'select', **chosen}
        shortlist = chosen['shortlist']
        needs = set()                                         # what the model must be able to do
        if images or any(m.images for m in history):
            needs.add('vision')
        if tools:
            needs.add('tools')
        if needs:
            shortlist = ([e for e in shortlist if needs <= set(await self.can(e['model']))]
                         or [{'model': m} for m in sorted(self.catalogue) if needs <= set(await self.can(m))])
        endpoints, answered = 0, False
        for rank, entry in enumerate(shortlist, 1):
            if endpoints >= 3:
                break
            yield {'step': 'working', 'text': f'Looking up {entry["model"]}…'}
            found = await self.resolve(entry['model'])
            yield {'step': 'lookup', 'rank': rank, **found}
            if not found['endpoint']:
                continue
            endpoints += 1
            if answered:
                continue
            # Try the next holder of this model before going on to the next model.
            for target in found['candidates']:
                yield {'step': 'working', 'text': f'Running on peer{target}…', 'peer': target}
                started = False
                try:
                    async for kind, value in self.ask_stream(Ask(prompt=prompt, history=history, images=images, tools=tools, model=entry['model'], peer=target), FIRST_WORD):
                        started = started or kind == 'delta'
                        yield {'step': kind, **({'text': value, 'model': entry['model'], 'peer': target} if kind == 'delta' else value)}
                        answered = answered or kind == 'answer'
                except HTTPException as e:
                    yield {'step': 'failed', 'model': entry['model'], 'peer': target, 'text': str(e.detail)}
                    if started:
                        raise
                    if 'Ollama failed' in str(e.detail):
                        break                   # all peers share one Ollama
                if answered:
                    break

    async def fallback(self, prompt, history, images, tools):
        """FALLBACK asked of Ollama directly, with no Select and no Lookup: all peers share one Ollama."""
        start, text = time.monotonic(), ''
        needs = set()
        if images or any(m.images for m in history):
            needs.add('vision')
        if tools:
            needs.add('tools')
        try:
            if FALLBACK not in self.catalogue or not needs <= set(await self.can(FALLBACK)):
                raise HTTPException(503, 'No model could answer.')
            messages = [m.model_dump(exclude_none=True) for m in [*history, Message(role='user', content=prompt, images=images)]]
            async for kind, value in self.write(FALLBACK, messages, tools):
                if kind == 'delta':
                    text += value
                    yield {'step': 'delta', 'text': value, 'model': FALLBACK, 'peer': self.number}
                else:
                    yield {'step': 'answer', **self.reply(FALLBACK, text, value, self.number, start)}
        except httpx.HTTPError as e:
            raise HTTPException(503, f'{FALLBACK} did not answer: {e!r}') from e

    async def query(self, question: Question):
        async def lines():
            async for event in self.pipeline(question.prompt, question.history, question.images, question.tools):
                yield json.dumps(event) + '\n'
        return StreamingResponse(lines(), media_type='application/x-ndjson', headers={'Cache-Control': 'no-cache'})

    async def network(self):
        """The overview for someone who has not joined: start here and ask every peer that is
        heard of for its routing table. Only for the demo; no real peer has this view."""
        async def one(number):
            try:
                r = await self.http.get(f'http://127.0.0.1:{HTTP_BASE + number}/api/peers', timeout=8)
                r.raise_for_status()
                return r.json()
            except (httpx.HTTPError, ValueError):
                return None

        seen, queue, up, models = {self.number}, [self.number], [], {}
        while queue:
            batch, queue = queue[:10], queue[10:]
            for info in await asyncio.gather(*(one(n) for n in batch)):
                if info is None:
                    continue
                up.append(info['peer'])
                for c in info['contacts']:
                    if c['peer'] not in seen and 1 <= c['peer'] <= MAX_PEERS:
                        seen.add(c['peer'])
                        queue.append(c['peer'])
                for m in info['models']:
                    row = models.setdefault(m['model'], {'holders': 0, 'READY': 0, 'SEEDER': 0, 'BUSY': 0})
                    row['holders'] += 1
                    if m['state'] in row:
                        row[m['state']] += 1
        # What each model can do, and the context size it is loaded with (all peers share one Ollama).
        try:
            loaded = {m['name']: m.get('context_length') for m in (await self.ollama('/api/ps', timeout=5))['models']}
            for name, row in models.items():
                row.update(capabilities=await self.can(name), context=loaded.get(name))
        except httpx.HTTPError:
            pass
        return {'seed': self.number, 'peers': sorted(up), 'known': len(seen), 'models': models}

    async def check(self, number, model):
        """Phase 2: is the holder there, and what is its state now?"""
        try:
            r = await self.http.get(f'http://127.0.0.1:{HTTP_BASE + number}/status',
                                    params={'model': model}, timeout=6)
            r.raise_for_status()
            return r.json()
        except (httpx.HTTPError, ValueError):
            return {'peer': number, 'state': 'UNREACHABLE'}

    async def shape(self, model):
        if model not in self.shapes:
            info = (await self.ollama('/api/show', {'model': model}, timeout=20)).get('model_info', {})
            find = lambda end, default: next((int(v) for k, v in info.items() if k.endswith(end)), default)
            self.shapes[model] = (find('.block_count', 24), find('.embedding_length', 2048))
        return self.shapes[model]

    async def place(self, model, holders):
        """Phase 3: which peer would run which layers. A plan only; Ollama cannot load part of a model.
        Memory and speed are pretend values, so only the layer ranges are reported, not times."""
        layers, hidden = await self.shape(model)
        size = self.catalogue[model]['size']
        layer = max(1, size // layers)
        per_layer = (layer * 2e-10, 1e-7)
        costs = Costs(layers, hidden, layer, 4 * hidden, size // 50, per_layer, per_layer, 1e-3, 1e-3)
        # Idle fast peers with much memory first; the exact search grows fast, so six at most.
        best = sorted(holders, key=lambda h: (h['state'] == 'BUSY', -h['memory_gb'], h['speed'], h['peer']))[:6]
        peers = {str(h['peer']): Hardware(h['speed'], int(h['memory_gb'] * 1e9 * 0.9)) for h in best}
        link = (2e-3, 1.25e8)
        links = {(a, b): link for a in [*peers, 'client'] for b in [*peers, 'client']}
        found = await asyncio.to_thread(best_plan, costs, peers, links, IN_TOKENS, OUT_TOKENS)
        stages = [{'peer': int(p), 'from': a, 'to': b} for p, a, b in found[1]] if found else []
        return {'layers': layers, 'size_gb': round(size / 1e9, 2), 'stages': stages,
                'considered': [int(p) for p in peers]}

    async def resolve(self, model: str):
        """Phases 1 to 4 of LLMMS Lookup for one model."""
        key = self.model_key(model)
        records, rounds, near, answered_with = await self.providers(key)
        found = [{'peer': int(p), 'state': r[1], 'memory_gb': r[2], 'speed': r[3],
                  'expires_in': int(r[0] - time.time())} for p, r in sorted(records.items(), key=lambda x: int(x[0]))]
        replies = await asyncio.gather(*(self.check(h['peer'], model) for h in found))
        checked = [{**h, 'state': r['state']} for h, r in zip(found, replies)]
        alive = [h for h in checked if h['state'] in STATES]
        plan = await self.place(model, alive) if alive else None
        endpoint, candidates = None, []
        if plan:
            # A holder of the whole model: the fastest Ready one, otherwise the fastest Seeder,
            # a Busy one only as the last resort. The planner is needed only if none can hold it.
            order = lambda h: (STATES.index(h['state']), h['speed'], h['peer'])
            fits = sorted((h for h in alive if h['memory_gb'] * 0.9 >= plan['size_gb'] * 1.1), key=order)
            if fits:
                candidates = [h['peer'] for h in fits[:ATTEMPTS]]
                plan['stages'] = [{'peer': candidates[0], 'from': 0, 'to': plan['layers']}]
                why = f"fastest {fits[0]['state'].title()} holder"
            elif plan['stages']:
                candidates = [plan['stages'][0]['peer']]
                why = 'first stage of the planned split: no holder fits the whole model'
            if candidates:
                chosen = candidates[0]
                endpoint = {'peer': chosen, 'path': f'peer{chosen}/v1/chat/completions', 'why': why}
        return {'model': model, 'key': key.hex(), 'discover': {'rounds': rounds, 'closest': near,
                'records_from': answered_with, 'holders': found}, 'check': checked, 'plan': plan,
                'endpoint': endpoint, 'candidates': candidates}

    # ---------------------------------------------------------------- answering
    async def ask(self, ask: Ask):
        """Call the endpoint that Lookup returned."""
        url = f'http://127.0.0.1:{HTTP_BASE + ask.peer}/v1/chat/completions'
        start = time.monotonic()
        try:
            question = Message(role='user', content=ask.prompt, images=ask.images)
            r = await self.http.post(url, json={'model': ask.model, 'tools': ask.tools,
                                                'messages': [m.model_dump(exclude_none=True) for m in [*ask.history, question]]})
        except httpx.HTTPError as e:
            raise HTTPException(502, f'peer{ask.peer} did not answer') from e
        if r.status_code != 200:
            raise HTTPException(r.status_code, f'peer{ask.peer}: {r.text[:300]}')
        return {**r.json(), 'served_by': ask.peer, 'seconds': round(time.monotonic() - start, 1)}

    def reply(self, model, text, done, peer, start):
        """The answer in the form of a chat completion."""
        return {'object': 'chat.completion', 'model': model, 'served_by': peer, 'seconds': round(time.monotonic() - start, 1),
                'choices': [{'index': 0, 'finish_reason': done['finish_reason'],
                             'message': {'role': 'assistant', 'content': text, 'tool_calls': done['tool_calls']}}],
                'usage': done['usage']}

    async def ask_stream(self, ask: Ask, wait):
        """ask(), but ('delta', text) as the peer's model writes, then ('answer', the reply).
        A model that says nothing for `wait` seconds has failed."""
        url = f'http://127.0.0.1:{HTTP_BASE + ask.peer}/v1/chat/completions'
        start, text = time.monotonic(), ''
        messages = [m.model_dump(exclude_none=True) for m in [*ask.history, Message(role='user', content=ask.prompt, images=ask.images)]]
        try:
            async with self.http.stream('POST', url, timeout=httpx.Timeout(10, read=wait), json={
                    'model': ask.model, 'tools': ask.tools, 'messages': messages, 'stream': True}) as r:
                if r.status_code != 200:
                    raise HTTPException(r.status_code, f'peer{ask.peer}: {(await r.aread()).decode()[:300]}')
                async for line in r.aiter_lines():
                    if not line:
                        continue
                    part = json.loads(line)
                    if 'error' in part:
                        raise HTTPException(502, f'peer{ask.peer}: {part["error"]}')
                    if 'delta' in part:
                        text += part['delta']
                        yield 'delta', part['delta']
                    if 'done' in part:
                        yield 'answer', self.reply(ask.model, text, part['done'], ask.peer, start)
                        return
        except httpx.ReadTimeout as e:
            raise HTTPException(504, f'Ollama failed: {ask.model} said nothing for {wait} s') from e
        except httpx.HTTPError as e:
            raise HTTPException(502, f'peer{ask.peer} did not answer') from e
        raise HTTPException(502, f'peer{ask.peer} stopped before the answer was complete')

    async def write(self, model, messages, tools=None, wait=280):
        """Ollama's answer as it is written: ('delta', text) pieces, then ('done', the rest).
        Closing this stops the model. `wait` is how long Ollama may stay silent."""
        body = {'model': model, 'messages': messages, 'stream': True, 'think': False}
        if tools:
            body['tools'] = tools
        calls = []
        for _ in range(2):
            async with self.http.stream('POST', self.args.ollama + '/api/chat', json=body,
                                        timeout=httpx.Timeout(10, read=wait)) as r:
                if r.status_code == 400 and 'think' in body:
                    del body['think']                                   # a model without that switch
                    continue
                if r.status_code != 200:
                    raise httpx.HTTPStatusError((await r.aread()).decode()[:300], request=r.request, response=r)
                async for line in r.aiter_lines():
                    if not line:
                        continue
                    part = json.loads(line)
                    message = part.get('message', {})
                    calls += message.get('tool_calls') or []
                    if message.get('content'):
                        yield 'delta', message['content']
                    if part.get('done'):
                        yield 'done', {'finish_reason': part.get('done_reason', 'stop'), 'tool_calls': calls or None,
                                       'usage': {'prompt_tokens': part.get('prompt_eval_count', 0),
                                                 'completion_tokens': part.get('eval_count', 0)}}
                        return

    async def stream(self, chat: Chat):
        """chat() as lines: {'delta': text} while the model writes, then {'done': ...}. A failure is a line too."""
        try:
            await asyncio.wait_for(self.lock.acquire(), 180)
        except asyncio.TimeoutError:
            yield json.dumps({'error': 'BUSY'}) + '\n'
            return
        try:
            self.later(self.publish(chat.model))                       # now BUSY
            try:
                async for kind, value in self.write(chat.model, [m.model_dump(exclude_none=True) for m in chat.messages], chat.tools):
                    yield json.dumps({kind: value}) + '\n'
            except httpx.HTTPError as e:
                yield json.dumps({'error': f'Ollama failed: {e!r}'}) + '\n'
            self.running = (0.0, set())
        finally:
            self.lock.release()
            self.later(self.publish(chat.model))                       # READY again

    async def chat(self, chat: Chat):
        """The endpoint of Phase 4: a chat-completion interface in front of Ollama.
        One request at a time per peer; others wait instead of being refused."""
        if chat.model not in self.models:
            raise HTTPException(404, 'This peer does not hold the model')
        if chat.stream:
            return StreamingResponse(self.stream(chat), media_type='application/x-ndjson', headers={'Cache-Control': 'no-cache'})
        try:
            await asyncio.wait_for(self.lock.acquire(), 180)
        except asyncio.TimeoutError:
            raise HTTPException(409, 'BUSY') from None
        try:
            self.later(self.publish(chat.model))                       # now BUSY
            body = {'model': chat.model, 'messages': [m.model_dump(exclude_none=True) for m in chat.messages],
                    'stream': False, 'think': False}
            if chat.tools:
                body['tools'] = chat.tools
            try:
                try:
                    reply = await self.ollama('/api/chat', body, timeout=280)
                except httpx.HTTPStatusError as e:
                    if e.response.status_code != 400:
                        raise
                    del body['think']                                   # a model without that switch
                    reply = await self.ollama('/api/chat', body, timeout=280)
            except httpx.HTTPError as e:
                raise HTTPException(502, f'Ollama failed: {e}') from e
            self.running = (0.0, set())
        finally:
            self.lock.release()
            self.later(self.publish(chat.model))                       # READY again
        return {'object': 'chat.completion', 'model': chat.model,
                'choices': [{'index': 0, 'finish_reason': reply.get('done_reason', 'stop'),
                             'message': {'role': 'assistant', 'content': reply['message']['content'],
                                         'tool_calls': reply['message'].get('tool_calls')}}],
                'usage': {'prompt_tokens': reply.get('prompt_eval_count', 0),
                          'completion_tokens': reply.get('eval_count', 0)}}

    async def status(self, model: str):
        return {'peer': self.number, 'model': model, 'state': await self.state(model),
                'memory_gb': self.memory_gb, 'speed': self.speed}


def create_app(peer):
    @asynccontextmanager
    async def lifespan(app):
        await peer.dht.listen(DHT_BASE + peer.number, interface=peer.args.bind)
        if peer.args.bootstrap:
            await peer.dht.bootstrap(peer.args.bootstrap)
        try:
            await peer.inventory()
        except Exception as e:
            print('Ollama not reachable yet:', repr(e), flush=True)
        task = asyncio.create_task(peer.maintenance())
        try:
            yield
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
            peer.dht.stop()
            await peer.http.aclose()

    app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)
    app.get('/')(lambda: FileResponse(HERE / 'web/peer.html'))
    app.get('/network')(lambda: FileResponse(HERE / 'web/index.html'))
    app.get('/api/network')(peer.network)
    app.get('/status')(peer.status)
    app.get('/api/peers')(peer.peers)
    app.get('/api/find')(peer.find)
    app.post('/api/rejoin')(peer.rejoin)
    app.get('/api/lookup')(peer.resolve)
    app.post('/api/query')(peer.query)
    app.post('/api/ask')(peer.ask)
    app.post('/v1/chat/completions')(peer.chat)

    @app.get('/health')
    async def health():
        return {'peer': peer.number, 'id': peer.id.hex(), 'neighbors': len(peer.dht.bootstrappable_neighbors())}
    return app


if __name__ == '__main__':
    p = argparse.ArgumentParser()
    p.add_argument('--peer', type=int, required=True, help='1 to 100')
    p.add_argument('--bind', default='127.0.0.1')
    p.add_argument('--ollama', default='http://127.0.0.1:11434')
    p.add_argument('--select', default='http://127.0.0.1:8070', help='the Select service')
    p.add_argument('--models-per-peer', type=int, default=2)
    p.add_argument('--bootstrap', action='append', default=[], metavar='IP:PORT')
    args = p.parse_args()
    args.bootstrap = [(s.rsplit(':', 1)[0], int(s.rsplit(':', 1)[1])) for s in args.bootstrap]
    uvicorn.run(create_app(Peer(args)), host=args.bind, port=HTTP_BASE + args.peer)
