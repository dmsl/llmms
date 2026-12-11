// The picture of one LLMMS Lookup on a peer page: who was asked round by round, who has it, and
// the four steps in plain words. It only draws what the lookup returned.
(function () {
  const SVG = 'http://www.w3.org/2000/svg';
  const ROUND_MS = 900;

  const el = (tag, text, cls) => {
    const e = document.createElement(tag);
    if (text !== undefined) e.textContent = text;
    if (cls) e.className = cls;
    return e;
  };
  const shape = (tag, attrs, cls) => {
    const e = document.createElementNS(SVG, tag);
    Object.entries(attrs).forEach(([name, value]) => e.setAttribute(name, value));
    if (cls) e.setAttribute('class', cls);
    return e;
  };
  const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

  // Left to right: this peer, then the peers it asked in each round. A line comes from the
  // peer whose reply named the next one; the questions themselves are all sent by this peer.
  function tree(lookup, me, root) {
    const rounds = lookup.discover.rounds;
    const keepers = new Set(lookup.discover.records_from);       // those that gave the list
    const COLUMN = 120, ROW = 40, WIDTH = 78, HEIGHT = 28, TOP = 26;
    const columns = [[me], ...rounds.map(round => round.map(step => step.peer))];
    const tallest = Math.max(...columns.map(column => column.length));
    const chosen = lookup.endpoint?.peer;
    // A last column for the chosen peer, with room underneath for the line to it.
    const size = { w: (columns.length + (chosen ? 1 : 0)) * COLUMN, h: TOP + tallest * ROW + (chosen ? 22 : 0) };
    const svg = shape('svg', { viewBox: `0 0 ${size.w} ${size.h}`, role: 'img', 'aria-label': `Search for ${lookup.model}` }, 'p2p-tree');
    svg.style.maxWidth = `${size.w * 1.15}px`;
    const lines = shape('g', {}), boxes = shape('g', {});
    svg.append(lines, boxes);

    const placed = new Map();
    columns.forEach((column, i) => {
      const x = i * COLUMN + (COLUMN - WIDTH) / 2;
      const title = shape('text', { x: x + WIDTH / 2, y: 14, 'text-anchor': 'middle' }, `p2p-column when-${i}`);
      title.textContent = i ? `round ${i}` : 'you';
      boxes.append(title);
      column.forEach((n, j) => {
        const y = TOP + (tallest - column.length) * ROW / 2 + j * ROW;
        const step = i ? rounds[i - 1][j] : null;
        if (step) {
          // Who named this peer: the first earlier reply that did, else this peer knew it already.
          const teller = rounds.slice(0, i - 1).flat().find(earlier => earlier.new.includes(n));
          const from = placed.get(teller ? teller.peer : me);
          const x1 = from.x + WIDTH, y1 = from.y + HEIGHT / 2, y2 = y + HEIGHT / 2, mid = (x1 + x) / 2;
          lines.append(shape('path', { d: `M${x1} ${y1} C${mid} ${y1} ${mid} ${y2} ${x} ${y2}` }, `p2p-ask when-${i}`));
        }
        placed.set(n, { x, y });
        const link = shape('a', { href: `${root}peer${n}/` }, `p2p-node when-${i}`);
        const kind = [!i && 'me', keepers.has(n) && i && 'keeper', n === chosen && i && 'picked', step && !step.answered && 'silent'].filter(Boolean).join(' ');
        link.append(shape('rect', { x, y, width: WIDTH, height: HEIGHT, rx: 4 }, kind));
        const text = shape('text', { x: x + WIDTH / 2, y: y + 19, 'text-anchor': 'middle' }, kind);
        text.textContent = `peer${n}`;
        link.append(text);
        const hint = shape('title', {});
        hint.textContent = !i ? 'this peer' : !step.answered ? 'did not answer'
          : keepers.has(n) ? 'gave the list of holders' : `replied with ${plural(step.returned, 'closer peer')}`;
        link.append(hint);
        boxes.append(link);
      });
    });
    if (chosen) {
      const you = placed.get(me);
      const x = columns.length * COLUMN + (COLUMN - WIDTH) / 2, y = TOP + (tallest - 1) * ROW / 2;
      const low = size.h - 4, startX = you.x + WIDTH / 2, startY = you.y + HEIGHT;
      lines.append(shape('path', { d: `M${startX} ${startY} C${startX} ${low} ${startX + 30} ${low} ${startX + 60} ${low} L${x} ${low} C${x + WIDTH / 2} ${low} ${x + WIDTH / 2} ${low} ${x + WIDTH / 2} ${y + HEIGHT}` }, 'p2p-run'));
      const group = shape('g', {}, 'p2p-chosen');
      const title = shape('text', { x: x + WIDTH / 2, y: 14, 'text-anchor': 'middle' }, 'p2p-column-name');
      title.textContent = 'chosen';
      const link = shape('a', { href: `${root}peer${chosen}/` });
      const text = shape('text', { x: x + WIDTH / 2, y: y + 19, 'text-anchor': 'middle' });
      text.textContent = chosen === me ? `peer${chosen} (you)` : `peer${chosen}`;
      link.append(shape('rect', { x, y, width: WIDTH, height: HEIGHT, rx: 4 }), text);
      group.append(title, link);
      boxes.append(group);
    }
    return svg;
  }

  function holderList(lookup) {
    const list = el('div', undefined, 'p2p-holders');
    list.append(el('span', `Have ${lookup.model}:`, 'p2p-holders-title'));
    lookup.check.forEach(h => {
      const chosen = h.peer === lookup.endpoint?.peer;
      const item = el('a', `peer${h.peer}${chosen ? ' · chosen' : ''}`, `p2p-holder ${h.state.toLowerCase()}${chosen ? ' chosen' : ''}`);
      item.href = `../peer${h.peer}/`;
      item.title = h.state;
      list.append(item);
    });
    if (!lookup.check.length) list.append(el('span', 'nobody'));
    return list;
  }

  function stepCard(number, name, ...content) {
    const item = el('li');
    const body = el('div');
    body.append(el('strong', name), ...content);
    item.append(el('span', String(number), 'p2p-number'), body);
    return item;
  }

  // Shows the picture as it is after `done` rounds.
  function reveal(node, rounds, done) {
    node.querySelectorAll('.p2p-ask, .p2p-node, .p2p-column').forEach(item => {
      item.classList.toggle('shown', done >= Number(item.getAttribute('class').match(/when-(\d+)/)[1]));
    });
    node.classList.toggle('found', done >= rounds.length);
  }

  // Only the picture, animated, for the chat. A wide one scrolls on a phone instead of shrinking.
  function animated(svg, rounds) {
    const node = el('div');
    svg.style.minWidth = `${Math.min(460, svg.viewBox.baseVal.width)}px`;
    node.append(svg);
    reveal(node, rounds, 0);
    for (let i = 0; i <= rounds.length; i++) setTimeout(() => reveal(node, rounds, i), ROUND_MS * i + 50);
    return node;
  }

  // The demo's search. Its peers open in a new tab.
  window.lookupGraph = function (lookup, { me, root }) {
    const svg = tree(lookup, me, root);
    svg.querySelectorAll('a').forEach(link => link.setAttribute('target', '_blank'));
    return animated(svg, lookup.discover.rounds);
  };

  // A node's answer says who ran it, as (peer, first layer, end layer): one device, or several
  // that each run a part of the model.
  window.routeGraph = function (route) {
    const COLUMN = 120, WIDTH = 90, HEIGHT = 28, TOP = 26;
    const split = route.length > 1;
    const size = { w: (route.length + 1) * COLUMN, h: TOP + HEIGHT + (split ? 20 : 4) };
    const svg = shape('svg', { viewBox: `0 0 ${size.w} ${size.h}`, role: 'img', 'aria-label': 'The peers that ran the model' }, 'p2p-tree');
    svg.style.maxWidth = `${size.w * 1.15}px`;
    const text = (words, x, y, cls) => {
      const e = shape('text', { x, y, 'text-anchor': 'middle' }, cls);
      e.textContent = words;
      return e;
    };
    [null, ...route].forEach((stage, i) => {
      const x = i * COLUMN + (COLUMN - WIDTH) / 2, middle = x + WIDTH / 2;
      if (i) svg.append(shape('path', { d: `M${x - COLUMN + WIDTH} ${TOP + HEIGHT / 2} L${x} ${TOP + HEIGHT / 2}` }, `p2p-ask when-${i}`));
      const box = shape('g', {}, `p2p-node when-${i}`);
      const kind = stage ? 'picked' : 'me';
      box.append(shape('rect', { x, y: TOP, width: WIDTH, height: HEIGHT, rx: 4 }, kind),
        text(stage ? `peer${stage[0].slice(-6)}` : 'this node', middle, TOP + 19, kind));
      svg.append(text(stage ? split ? `part ${i}` : 'ran it' : 'asked', middle, 14, `p2p-column when-${i}`), box);
      if (stage && split) svg.append(text(`layers ${stage[1]}–${stage[2] - 1}`, middle, TOP + HEIGHT + 15, `p2p-column when-${i}`));
    });
    return animated(svg, route);
  };

  // Returns { node, play(), run(text, kind) }.
  window.lookupView = function (lookup, { me, details }) {
    const rounds = lookup.discover.rounds;
    const asked = rounds.reduce((sum, round) => sum + round.length, 0);
    const holders = lookup.check;
    const answering = holders.filter(h => ['READY', 'SEEDER', 'BUSY'].includes(h.state));
    const count = state => holders.filter(h => h.state === state).length;
    const states = [['READY', 'ready'], ['SEEDER', 'not loaded yet'], ['BUSY', 'busy']]
      .filter(([state]) => count(state)).map(([state, words]) => `${count(state)} ${words}`);
    if (holders.length > answering.length) states.push(`${holders.length - answering.length} not answering`);

    const dots = el('div', undefined, 'p2p-states');
    holders.forEach(h => {
      const dot = el('span', '', `p2p-state ${h.state.toLowerCase()}`);
      dot.title = `peer${h.peer}: ${h.state}`;
      dots.append(dot);
    });

    const chosen = holders.find(h => h.peer === lookup.endpoint?.peer);
    const reason = !chosen ? 'No peer can take this model.'
      : lookup.plan.stages.length > 1 ? `peer${chosen.peer} starts a planned split: no peer can hold the whole model.`
        : `peer${chosen.peer}, ${{ READY: 'which has it loaded', SEEDER: 'which has it but has not loaded it', BUSY: 'although it is busy: no other can' }[chosen.state]}. Fastest such peer with enough memory.`;
    const outcome = el('p', 'Nothing runs until you ask a question.');

    const from = lookup.discover.records_from.map(n => n === me ? 'you' : `peer${n}`).join(', ');
    const how = !rounds.length
      ? 'You store this model’s list yourself, so nobody had to be asked.'
      : `You asked ${plural(asked, 'peer')} in ${plural(rounds.length, 'round')}. `
        + (from ? `${from} gave you the list, so the search stopped.` : 'Nobody had a list for this model.');

    const steps = el('ol', undefined, 'p2p-steps');
    steps.append(
      stepCard(1, 'Find', el('p', how),
        el('p', holders.length ? `Found ${plural(holders.length, 'peer')} that have ${lookup.model}.` : `Nobody has ${lookup.model}.`)),
      stepCard(2, 'Check', el('p', holders.length ? `${states.join(', ')}.` : 'Nothing to check.'), dots),
      stepCard(3, 'Choose', el('p', reason)),
      stepCard(4, 'Run', outcome));

    const picture = el('figure');
    const key = el('figcaption');
    [['keeper', 'gave the list of holders'], ['ready', 'ready'], ['seeder', 'has it, not loaded'], ['busy', 'busy']]
      .forEach(([kind, words]) => key.append(el('span', words, `p2p-key ${kind}`)));
    picture.append(tree(lookup, me, '../'), holderList(lookup), key,
      el('p', 'Thin lines show who named whom; you send every question yourself. The green line goes to the peer chosen to answer.', 'p2p-note'));
    const grid = el('div', undefined, 'p2p-visual');
    grid.append(picture, steps);
    const node = el('div', undefined, 'p2p-view');
    node.append(grid);
    if (details) node.append(details);

    const show = done => reveal(node, rounds, done);
    show(rounds.length);

    return {
      node,
      play() {
        show(0);
        [...steps.children].forEach(item => item.classList.add('waiting'));
        steps.children[0].classList.remove('waiting');
        rounds.forEach((_, i) => setTimeout(() => show(i + 1), ROUND_MS * (i + 1)));
        [1, 2, 3].forEach(i => setTimeout(() => steps.children[i].classList.remove('waiting'), ROUND_MS * (rounds.length + i * 0.6)));
      },
      run(text, kind) {
        outcome.textContent = text;
        outcome.className = kind === 'error' ? 'p2p-error' : '';
        steps.children[3].classList.remove('waiting');
        steps.children[3].classList.toggle('done', kind === 'done');
      }
    };
  };
})();
