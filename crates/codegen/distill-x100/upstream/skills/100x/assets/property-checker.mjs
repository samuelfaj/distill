// Property checker. Copy into the project, for example .100x/must-not-break/property-checker.mjs.
// It explores every state a small model of the software can reach and checks the properties you wrote.
// This is explicit-state model checking with the project's own functions as the transitions.
// Replace the implementation block and the model block. Keep the engine below the line that says ENGINE.
//
//   node property-checker.mjs [--json]
//   MAX_STATES=500000 MAX_DEPTH=40 node property-checker.mjs
//   MAX_PINS=2000 is how many transitions of each step the pinned check asks about.
//   MAX_OFF_MODEL=2000 is how many states it follows after the code accepts a step the model forbids.
//   PROGRESS_SECONDS=15 is how often a long run says on stderr that it is still going. 0 turns that off.
//   A limit that is not a whole number (seconds for PROGRESS_SECONDS) stops the run with exit 2, and says which one.
//
// The six kinds of property, and where each one goes in the model.
//   state          init() and the shape of the state. Plain JSON data only, because states are compared as text.
//   transitions    actions[]. Each has pre (when it may run), apply (the project's own function, pure) and params (values to try).
//                  The values in params are part of the spec: a guard is only checked against a value somebody tried.
//                  Try zero, a negative, a fraction and a value past each limit. The values:<step> check fails when they are missing.
//                  A value counts where the step can run. In a state where pre refuses every value, a refusal says nothing about the value.
//   preconditions  action.pre. The checker runs the real apply on every state and every parameter. It must accept when
//                  pre says yes and refuse when pre says no. How a refusal looks is yours to say with refuses, on the action
//                  or on the model: 'throw' (an error is raised), 'unchanged' (the state comes back as it was), or leave it out
//                  for either. A step the code accepts against the spec is followed too, marked with a !, so the invariants
//                  judge what the code really does. A missing guard can open an endless set of states, so it follows at most
//                  MAX_OFF_MODEL of them and then says BOUNDED.
//   postconditions action.post(before, after, param), one function or a list of clauses. Checked on every transition that the
//                  exploration finds. Write one clause for each field the step changes. The pinned:<step> check fails when a
//                  changed field could take another value and every postcondition and invariant would still pass. It asks about
//                  a sample of values, so a pass is sampled, and not a proof (see below).
//                  free: { field: 'why' } leaves a field out, and pinned: 'why' leaves the check out. Both need a sentence.
//   invariants     invariants[]. Checked on every reachable state.
//   liveness       liveness[]. "From any state where from holds, a state where to holds is reached". It is decided under
//                  fairness: strong (the default) means every step that stays possible is eventually taken, so a run
//                  can only stay away from to forever by getting stuck. fairness 'none' also counts a loop that could
//                  be left but is never left. Liveness is decided only when the exploration was exhaustive.
//
// What the checks claim.
//   exhaustive   every reachable state of the model was visited. A pass is a proof for this model and these bounds
//                (the parameter values you listed and the state size you chose).
//   bounded      the exploration stopped at MAX_STATES, MAX_DEPTH or MAX_OFF_MODEL. A pass means no violation was found in
//                what was visited. It is not a proof, and every liveness line says "not decided".
//   sampled      the check asks about values it chose, and not about all of them. pinned:<step> puts in place of what a step made at
//                most 8 of the field's values elsewhere in the model, one up and one down for a number, and the numbers and words that
//                the step's postconditions and the invariants write out. A pass says that none of those got through. A value that is
//                in none of those places is not asked.
// The model is a claim about the software. The proof covers the model, and the checks named guard and post tie the real
// functions to it. Say in the assumptions what the model leaves out.
const num = (value, fallback) => (value === undefined ? fallback : Number(value));
const MAX_STATES = num(process.env.MAX_STATES, 200000);
const MAX_DEPTH = num(process.env.MAX_DEPTH, Infinity);

// ---- The implementation under test. Replace with imports of the project's own functions, which must be pure. ----
function pay(state, amount) {
  if (state.status !== 'open') throw new Error('the order is not open');
  if (!Number.isInteger(amount) || amount < 1) throw new Error('the amount must be a positive whole number');
  if (state.paid + amount > state.total) throw new Error('the payment is more than what is owed');
  const paid = state.paid + amount;
  return { ...state, paid, status: paid === state.total ? 'paid' : 'open' };
}
function ship(state) {
  if (state.status !== 'paid') throw new Error('only a paid order ships');
  return { ...state, status: 'shipped' };
}
function deliver(state) {
  if (state.status !== 'shipped') throw new Error('only a shipped order is delivered');
  return { ...state, status: 'delivered' };
}
function cancel(state) {
  if (state.status !== 'open' && state.status !== 'paid') throw new Error('this order can no longer be cancelled');
  return { ...state, status: 'cancelled' };
}
function refund(state) {
  if (state.status !== 'cancelled') throw new Error('only a cancelled order is refunded');
  if (state.refunded >= state.paid) throw new Error('nothing is left to refund');
  return { ...state, refunded: state.paid };
}

// ---- The model. Replace with the properties of the project. ----
const settled = (s) => s.status === 'delivered' || (s.status === 'cancelled' && s.refunded === s.paid);
const model = {
  name: 'order workflow, total 3',
  // Say what the model leaves out. Each line is printed with the result.
  assumptions: [
    'the total is 3, and a payment is a whole number of units from 1 to 3, so zero, a negative and a fraction must be refused',
    'one order at a time, with no concurrent callers',
    'every step that stays possible is eventually taken (strong fairness)',
  ],
  // Every refusal in this code is an error, so a step that quietly hands the same order back is a fault. Leave this out to accept either.
  refuses: 'throw',
  init: () => ({ total: 3, status: 'open', paid: 0, refunded: 0 }),
  // terminal(state) says where the software may stop. Any other state with no possible step is a deadlock.
  terminal: settled,
  actions: [
    {
      name: 'pay',
      // The values tried are part of the spec, because a guard is only checked against a value somebody tried. Zero, a negative,
      // a fraction and a value past each limit, so that the guards which refuse them are checked and pre has to say whole number.
      params: () => [-1, 0, 0.5, 1, 1.5, 2, 3, 4],
      pre: (s, amount) => s.status === 'open' && Number.isInteger(amount) && amount >= 1 && s.paid + amount <= s.total,
      apply: pay,
      // One clause for each field the step changes: paid, and status.
      post: [
        (before, after, amount) => after.paid === before.paid + amount || 'paid must grow by exactly the amount',
        (before, after) => after.status === (after.paid === after.total ? 'paid' : 'open') || 'the order is paid exactly when nothing is owed',
      ],
    },
    {
      name: 'ship',
      pre: (s) => s.status === 'paid',
      apply: ship,
      post: [
        (before, after) => after.status === 'shipped' || 'shipping must end in shipped',
        (before, after) => after.paid === before.paid || 'shipping must not change the money',
      ],
    },
    {
      name: 'deliver',
      pre: (s) => s.status === 'shipped',
      apply: deliver,
      post: (before, after) => after.status === 'delivered' || 'delivering must end in delivered',
    },
    {
      name: 'cancel',
      pre: (s) => s.status === 'open' || s.status === 'paid',
      apply: cancel,
      post: [
        (before, after) => after.status === 'cancelled' || 'cancelling must end in cancelled',
        (before, after) => after.paid === before.paid || 'cancelling must not change what was paid',
      ],
    },
    {
      name: 'refund',
      pre: (s) => s.status === 'cancelled' && s.refunded < s.paid,
      apply: refund,
      post: (before, after) => after.refunded === before.paid || 'a refund must return exactly what was paid',
    },
  ],
  invariants: [
    { name: 'money-in-bounds', holds: (s) => (s.refunded >= 0 && s.refunded <= s.paid && s.paid <= s.total) || 'refunded <= paid <= total broke' },
    { name: 'shipped-means-paid', holds: (s) => !['shipped', 'delivered'].includes(s.status) || s.paid === s.total || 'an order left without full payment' },
    { name: 'refund-only-after-cancel', holds: (s) => s.refunded === 0 || s.status === 'cancelled' || 'money was refunded on an order that is not cancelled' },
  ],
  liveness: [
    { name: 'every-started-order-settles', from: (s) => s.paid > 0 || s.status !== 'open', to: settled },
    { name: 'a-cancelled-order-is-refunded', from: (s) => s.status === 'cancelled' && s.paid > 0, to: (s) => s.refunded === s.paid },
  ],
};

// ---- ENGINE. No need to edit below this line. ----
// The version of this engine. A project that copied an older one keeps working, and meets the newer checks when it copies this one again.
// To upgrade, replace everything below the ENGINE line and keep the implementation and the model. Nothing here needs a line above it
// except MAX_STATES and MAX_DEPTH, which every engine has read from there.
const ENGINE_VERSION = 2;
// A limit is a whole number, or the run is refused with the name of the limit and what was given. A typo must not switch a bound off, and a
// 0 must not quietly become another number. Infinity is the one way to say that there is no limit.
const settingProblems = [];
const setting = (name, fallback, least, whole = true) => {
  const text = process.env[name];
  if (text === undefined) return fallback;
  const value = Number(text);
  if (text.trim() !== '' && (whole ? Number.isInteger(value) : Number.isFinite(value)) && value >= least) return value;
  settingProblems.push(`${name} is ${whole ? 'a whole number' : 'a number'} from ${least}, and it is ${JSON.stringify(text)}`);
  return fallback;
};
for (const [name, value, least] of [['MAX_STATES', MAX_STATES, 1], ['MAX_DEPTH', MAX_DEPTH, 0]]) {
  if (process.env[name] !== undefined && value !== Infinity && !(Number.isInteger(value) && value >= least)) settingProblems.push(`${name} is a whole number from ${least}, and it is ${JSON.stringify(process.env[name])}`);
}
const MAX_PINS = setting('MAX_PINS', 2000, 1); // how many transitions of one step the pinned check asks about
const MAX_OFF_MODEL = setting('MAX_OFF_MODEL', 2000, 1); // how many states are followed after the code accepts a step the model forbids
const PROGRESS_SECONDS = setting('PROGRESS_SECONDS', 15, 0, false); // 0 is off
if (settingProblems.length) {
  console.error(`The settings cannot be read.\n${settingProblems.map((problem) => `  ${problem}`).join('\n')}`);
  process.exit(2);
}
const startedAt = Date.now();
let lastSaid = startedAt;
// A long run says that it is alive, on stderr so the answer on stdout stays clean. The explorer is one synchronous loop, so it asks the clock itself.
function progress(what) {
  if (!PROGRESS_SECONDS) return;
  const now = Date.now();
  if (now - lastSaid < PROGRESS_SECONDS * 1000) return;
  lastSaid = now;
  process.stderr.write(`still going after ${Math.round((now - startedAt) / 1000)} s: ${what()}\n`);
}
// A model that cannot be run is refused with a sentence and exit 2, before anything is said about it.
const cannotRead = (what) => { console.error(`The model cannot be read.\n  ${what}`); process.exit(2); };
const why = (error) => (error instanceof Error ? error.message : String(error));
const canon = (value) => {
  try {
    return JSON.stringify(value, (key, item) => (item && typeof item === 'object' && !Array.isArray(item)
      ? Object.fromEntries(Object.keys(item).sort().map((name) => [name, item[name]]))
      : item));
  } catch (error) {
    return cannotRead(`a state or a value is not plain JSON data, and states are compared as text: ${why(error)}`);
  }
};
const say = (value) => { const text = JSON.stringify(value) ?? String(value); return text.length > 150 ? `${text.slice(0, 147)}...` : text; };
const labelOf = (action, param) => (param === undefined ? action.name : `${action.name}(${JSON.stringify(param)})`);
const english = (list) => (list.length < 2 ? list.join('') : `${list.slice(0, -1).join(', ')} and ${list.at(-1)}`);
const verdict = (value) => (value === true || value === undefined ? null : typeof value === 'string' ? value : 'it is false');
// The model's own functions can throw. In a check of a state the run reached, a throw is that check failing, as a sentence with the step that led there.
// In the definition of the model (init, params, pre, terminal, a liveness test) it is a model that cannot be read, and nothing is said about it.
const thrown = (error) => `it threw: ${why(error)}`;
// A postcondition is one function or a list of clauses. The first clause that does not hold is the answer, as its sentence.
const firstBad = (post, ...args) => {
  for (const clause of [post ?? []].flat()) {
    let bad;
    try { bad = verdict(clause(...args)); } catch (error) { bad = thrown(error); }
    if (bad) return bad;
  }
  return null;
};
const invariantBad = (invariant, state) => { try { return verdict(invariant.holds(state)); } catch (error) { return thrown(error); } };
const reasoned = (value) => typeof value === 'string' && value.trim().length >= 12;

// A model that cannot be read is refused before anything is explored. An opt-out is a sentence with a reason, never a bare false.
const REFUSALS = ['either', 'throw', 'unchanged'];
const refusalOf = (action) => { const style = action.refuses ?? model.refuses ?? 'either'; return style === true ? 'either' : style; };
const problems = [];
if (model.refuses !== undefined && !REFUSALS.includes(model.refuses)) problems.push(`refuses on the model is 'throw', 'unchanged' or 'either', and it is ${say(model.refuses)}`);
if (model.pinned !== undefined && !reasoned(model.pinned)) problems.push('pinned on the model takes a sentence that says why the changed fields are not asked about. Leave it out to keep the check on');
for (const action of model.actions) {
  const at = `the step ${action.name}: `;
  if (![undefined, true, false, ...REFUSALS].includes(action.refuses)) problems.push(`${at}refuses is 'throw', 'unchanged', 'either' or false, and it is ${say(action.refuses)}`);
  if (action.leavesOut !== undefined && !reasoned(action.leavesOut)) problems.push(`${at}leavesOut takes a sentence that says why the values are left out. Leave it out to keep the check on`);
  if (action.pinned !== undefined && !reasoned(action.pinned)) problems.push(`${at}pinned takes a sentence that says why the changed fields are not asked about. Leave it out to keep the check on`);
  if (action.free !== undefined && (!action.free || typeof action.free !== 'object' || Array.isArray(action.free) || !Object.values(action.free).every(reasoned))) problems.push(`${at}free is { field: 'why' }, a sentence for each field`);
}
if (problems.length) {
  console.error(`The model cannot be read.\n${problems.map((problem) => `  ${problem}`).join('\n')}`);
  process.exit(2);
}

const keys = [];
const states = [];
const depths = [];
const out = [];
const parent = [];
const off = []; // true for a state that exists only because the code accepted a step the model forbids, or that came from one
const seen = new Map();
let truncated = false;
const stoppedBy = new Set(); // which limit ended the search: states, depth or off-model
let offCount = 0;
let transitions = 0;

const results = new Map(); // check name -> { ok, detail, trace, count }
const register = (name) => { if (!results.has(name)) results.set(name, { ok: true, more: 0, count: 0 }); return results.get(name); };
// The steps to a failure are built only for the first one, because a long run of failures must not cost a path each.
function fail(name, message, at, extra) {
  const entry = register(name);
  if (!entry.ok) { entry.more += 1; return; }
  entry.ok = false;
  entry.message = message;
  entry.labels = at === null ? [] : [...pathTo(at), ...(extra ? [extra] : [])];
  entry.at = at;
}
const pathTo = (index) => { const labels = []; for (let at = index; parent[at]; at = parent[at][0]) labels.unshift(parent[at][1]); return labels; };

function discover(state, from, label) {
  const key = canon(state);
  const known = seen.get(key);
  if (known !== undefined) return known;
  // A guard that is missing can let the code open an endless set of states, such as a payment that may be negative. The ones that come from a
  // step the model forbids are followed so the invariants judge them, up to MAX_OFF_MODEL, and the search says it was cut there.
  const outside = (typeof label === 'string' && label.startsWith('!')) || (from !== null && off[from]);
  if (outside && offCount >= MAX_OFF_MODEL) { truncated = true; stoppedBy.add('off-model'); return -1; }
  if (states.length >= MAX_STATES) { truncated = true; stoppedBy.add('states'); return -1; }
  const index = states.length;
  seen.set(key, index);
  keys.push(key);
  states.push(state);
  depths.push(from === null ? 0 : depths[from] + 1);
  out.push([]);
  off.push(outside);
  if (outside) offCount += 1;
  parent.push(from === null ? null : [from, label]);
  return index;
}

let initial;
try { initial = model.init(); } catch (error) { cannotRead(`init threw: ${why(error)}`); }
const startStates = Array.isArray(initial) ? initial : [initial];
for (const state of startStates) discover(state, null, null);
// The pinned check asks about fields, so it needs states that have them.
const fielded = startStates.every((state) => Boolean(state) && typeof state === 'object' && !Array.isArray(state));
// A step that hands back nothing, or a thing that is not a state, has not made a state. It is reported, and no state is followed from it.
const isState = (value) => value !== undefined && (!fielded || (value !== null && typeof value === 'object' && !Array.isArray(value)));
for (const invariant of model.invariants ?? []) register('inv:' + invariant.name);
for (const action of model.actions) {
  register('guard:' + action.name);
  register('post:' + action.name);
  if (fielded) register('pinned:' + action.name);
  if (action.params) register('values:' + action.name);
}
register('pure');
register('deadlock');
register('coverage');
const fired = new Set();
const terminal = model.terminal ?? (() => false);
const stops = (state) => { try { return Boolean(terminal(state)); } catch (error) { return cannotRead(`terminal threw on ${say(state)}: ${why(error)}`); } };

// Two notebooks the loop fills for the checks that run after it. tried: which values each step was run with, whether pre accepted them, and whether
// they were refused where the step could run (live: pre said yes to some value of the list in that state). A value refused in a state where pre refuses
// every value was refused because of the state, and says nothing about the value. kept: some of the transitions each step made, the state before it,
// the value and the state after it.
const tried = new Map();
const kept = new Map();
const noteTried = (action, param, allowed, live) => {
  const book = tried.get(action.name) ?? new Map();
  tried.set(action.name, book);
  const key = canon(param);
  const row = book.get(key) ?? { value: param, allowed: false, refused: false, live: false };
  if (allowed) row.allowed = true; else if (live) row.refused = true;
  if (live) row.live = true;
  book.set(key, row);
};
const keep = (action, at, param, next) => {
  if (!fielded) return;
  const book = kept.get(action.name) ?? { total: 0, list: [] };
  kept.set(action.name, book);
  book.total += 1;
  if (book.list.length < MAX_PINS) book.list.push({ at, param, next });
};

for (let i = 0; i < states.length; i += 1) {
  let state = states[i];
  if ((i & 15) === 0) progress(() => 'visited ' + i + ' of the ' + states.length + ' states found so far, ' + transitions + ' transitions');
  for (const invariant of model.invariants ?? []) {
    const entry = register('inv:' + invariant.name);
    entry.count += 1;
    const bad = invariantBad(invariant, state);
    if (bad) fail('inv:' + invariant.name, bad, i);
  }
  if (depths[i] >= MAX_DEPTH) { truncated = true; stoppedBy.add('depth'); continue; }
  let enabledCount = 0;
  for (const action of model.actions) {
    const guard = register('guard:' + action.name);
    let list = [undefined];
    if (action.params) {
      try { list = action.params(state); } catch (error) { cannotRead(`the step ${action.name}: params threw on ${say(state)}: ${why(error)}`); }
      if (!Array.isArray(list)) cannotRead(`the step ${action.name}: params returns a list of values, and it returned ${say(list)} on ${say(state)}`);
    }
    // pre answers for every value of the list before any of them is run. The step can run in this state when pre says yes to some value (live),
    // and only then does a refusal of another value say something about that value.
    const answers = list.map((param) => {
      try { return Boolean(action.pre(state, param)); } catch (error) { return cannotRead(`the step ${action.name}: pre threw on ${say(state)}${param === undefined ? '' : ` with ${say(param)}`}: ${why(error)}`); }
    });
    const live = answers.some(Boolean);
    for (const [at, param] of list.entries()) {
      const label = labelOf(action, param);
      const allowed = answers[at];
      // values and pinned ask about the model's own states. A state that exists only because the code accepted a forbidden step would give
      // them values and transitions the model never meant.
      if (action.params && !off[i]) noteTried(action, param, allowed, live);
      if (allowed) {
        enabledCount += 1;
        let next;
        try {
          next = action.apply(state, param);
        } catch (error) {
          fail('guard:' + action.name, 'the model allows ' + label + ' but the implementation refused it: ' + why(error), i, label);
          continue;
        }
        fired.add(action.name);
        if (!isState(next)) {
          fail('post:' + action.name, label + ' returned ' + say(next) + ', and that is not a state' + (fielded ? ' (an object with fields)' : ''), i, label);
          continue;
        }
        guard.count += 1;
        if (canon(state) !== keys[i]) {
          fail('pure', label + ' changed the state it was given. Return a new state and leave the old one alone', i, label);
          states[i] = JSON.parse(keys[i]);
          state = states[i];
        }
        const post = register('post:' + action.name);
        post.count += 1;
        const bad = firstBad(action.post, state, next, param);
        if (bad) fail('post:' + action.name, bad, i, label);
        const target = discover(next, i, label);
        transitions += 1;
        if (target !== -1) out[i].push([label, target]);
        if (!off[i]) keep(action, i, param, next);
      } else if (action.refuses !== false) {
        // How the model wants a refusal to look: an error, the state back as it was, or either one.
        const style = refusalOf(action);
        let applied = null;
        let raised = false;
        try {
          applied = action.apply(state, param);
        } catch {
          raised = true;
        }
        if (canon(state) !== keys[i]) {
          fail('pure', label + ' changed the state it was given although the model refuses it. Return a new state and leave the old one alone', i, label);
          states[i] = JSON.parse(keys[i]);
          state = states[i];
        }
        if (raised) {
          if (style === 'unchanged') fail('guard:' + action.name, 'the model forbids ' + label + ' and expects the state back as it was, but the implementation raised an error', i, label);
          else guard.count += 1;
          continue;
        }
        if (!isState(applied)) {
          fail('guard:' + action.name, 'the model forbids ' + label + ' but the implementation returned ' + say(applied) + ' instead of refusing it, and that is not a state', i, label);
          continue;
        }
        if (canon(applied) === keys[i]) {
          if (style === 'throw') fail('guard:' + action.name, 'the model forbids ' + label + ' and expects an error, but the implementation returned the state unchanged', i, label);
          else guard.count += 1;
        } else {
          fail('guard:' + action.name, 'the model forbids ' + label + ' but the implementation accepted it and changed the state to ' + say(applied), i, label);
          // What the code really does is reachable too, so the invariants judge it. A step the code accepts and the spec forbids is marked with a !.
          const target = discover(applied, i, '!' + label);
          transitions += 1;
          if (target !== -1) out[i].push(['!' + label, target]);
        }
      }
    }
  }
  if (enabledCount === 0 && !stops(state)) fail('deadlock', 'no step is possible and the model does not call this a stopping point', i);
}

const exhaustive = !truncated;
const never = model.actions.filter((action) => !fired.has(action.name) && action.optional !== true).map((action) => action.name);
if (never.length && exhaustive) fail('coverage', 'these steps were never possible in any reachable state: ' + never.join(', ') + '. Check the model, or mark one optional', null);

// values:<step>. A guard is only checked against a value somebody tried, so the list of values is itself checked. A step that is only
// ever tried with 1 to 3 cannot tell a deleted guard from a kept one. Zero, a negative, a fraction and a value past each limit are asked for.
function checkValues(action) {
  const entry = register('values:' + action.name);
  const rows = [...(tried.get(action.name)?.values() ?? [])];
  if (rows.length === 0) { entry.note = 'no value was tried'; return; }
  const shown = say(rows.map((row) => row.value));
  if (action.leavesOut !== undefined) { entry.note = 'tried ' + shown + '. Some kinds of value are left out on purpose: ' + action.leavesOut; return; }
  // A value counts where the step can run. In a state where pre refuses every value the refusal comes from the state, so a fraction that was only
  // offered there never reached the guard that tells a whole number from a fraction.
  const live = rows.filter((row) => row.live);
  if (live.length === 0) { entry.note = 'tried ' + shown + ', but in no state could the step run, so no guard was asked about any of it'; return; }
  // Zero, a negative and a fraction are asked of a step on numbers. A value that is not a number and that the model refuses (a null, an undefined, a word)
  // is a probe of the type test: it is left out of the question and does not switch it off, so a list of 1, 2, 3 and null is asked for the same kinds as
  // a list of 1, 2 and 3. A step that the model lets take a value that is not a number is not a step on numbers. A list with no number in it is one of those,
  // because in a state where the step can run the model accepts some value of the list.
  if (live.some((row) => row.allowed && typeof row.value !== 'number')) { entry.note = 'tried ' + shown + '. They are not all numbers, so zero, a negative and a fraction are not asked for'; return; }
  const numeric = live.filter((row) => typeof row.value === 'number');
  const values = numeric.map((row) => row.value);
  const accepted = numeric.filter((row) => row.allowed).map((row) => row.value);
  const refused = numeric.filter((row) => row.refused).map((row) => row.value);
  const missing = [];
  const deadOnly = [];
  for (const [kind, is] of [['zero', (value) => value === 0], ['a negative', (value) => value < 0], ['a fraction', (value) => Number.isFinite(value) && !Number.isInteger(value)]]) {
    if (values.some((value) => is(value))) continue;
    missing.push(kind);
    if (rows.some((row) => !row.live && typeof row.value === 'number' && is(row.value))) deadOnly.push(kind);
  }
  if (accepted.length) {
    const least = Math.min(...accepted);
    const most = Math.max(...accepted);
    if (!refused.some((value) => value > most)) missing.push('a value above ' + most + ', the most the model allows');
    if (!refused.some((value) => value < least)) missing.push('a value below ' + least + ', the least the model allows');
  }
  if (missing.length) {
    const only = deadOnly.length ? ' where the step can run (' + english(deadOnly) + (deadOnly.length === 1 ? ' was' : ' were') + ' tried only in states where pre refuses every value, which asks no guard anything)' : '';
    fail('values:' + action.name, action.name + ' was tried with ' + shown + ' and the list is missing ' + english(missing) + only + '. A guard against a value nobody tried is never checked, so deleting it would pass. Add the values to params and let pre refuse them, or say why they cannot arrive with leavesOut', null);
    return;
  }
  entry.note = 'tried ' + shown;
}

// pinned:<step>. The value of a field after a step has to be said by a postcondition or an invariant. For every field that a step changed,
// other values are put in its place: the field's own values elsewhere in the model (at most 8 of them), one up and one down for a number, and
// the numbers and words that the postconditions of this step and the invariants write out, since a value the spec names is the one most
// likely to be let through. If one of them passes every postcondition and every invariant, nothing pins the field, and a defect that sets it
// wrongly cannot be seen. It is a sample: a value that is in none of those places is not asked about.
const POOL = 8;
const pool = new Map();
const poolCut = new Set(); // the fields that have more values in the model than the pool took
if (fielded) {
  for (const [at, state] of states.entries()) {
    if (off[at]) continue;
    for (const [field, value] of Object.entries(state)) {
      const book = pool.get(field) ?? new Map();
      pool.set(field, book);
      const key = canon(value);
      if (book.size < POOL) book.set(key, value);
      else if (!book.has(key)) poolCut.add(field);
    }
  }
}
const literalsOf = (fn) => {
  const found = { numbers: [], words: [] };
  let source;
  try { source = String(fn); } catch { return found; }
  for (const match of source.matchAll(/(?<![\w.$])\d+(?:\.\d+)?(?:[eE][+-]?\d+)?(?![\w$])/g)) found.numbers.push(Number(match[0]));
  for (const match of source.matchAll(/'((?:[^'\\\n]|\\.)*)'|"((?:[^"\\\n]|\\.)*)"/g)) found.words.push(match[1] ?? match[2]);
  return found;
};
const namedBy = (functions) => {
  const named = { numbers: new Set(), words: new Set() };
  for (const fn of functions) {
    const found = literalsOf(fn);
    for (const number of found.numbers) named.numbers.add(number);
    for (const word of found.words) named.words.add(word);
  }
  return named;
};
const invariantNames = namedBy((model.invariants ?? []).map((invariant) => invariant.holds));
function others(field, actual, named) {
  const list = new Map(pool.get(field) ?? []);
  const add = (value) => list.set(canon(value), value);
  if (typeof actual === 'number' && Number.isFinite(actual)) { add(actual + 1); add(actual - 1); for (const number of named.numbers) add(number); for (const number of invariantNames.numbers) add(number); }
  if (typeof actual === 'string') { for (const word of named.words) add(word); for (const word of invariantNames.words) add(word); }
  list.delete(canon(actual));
  return [...list.values()];
}
// A result is noticed when a postcondition of the step or an invariant says no, or throws.
function noticed(action, before, after, param) {
  if (firstBad(action.post, before, after, param)) return true;
  return (model.invariants ?? []).some((invariant) => invariantBad(invariant, after));
}
function checkPinned(action) {
  const entry = register('pinned:' + action.name);
  const reason = action.pinned ?? model.pinned;
  if (reason !== undefined) { entry.note = 'left out on purpose: ' + reason; return; }
  const book = kept.get(action.name);
  if (!book) { entry.note = 'the step never ran, so no field was asked about'; return; }
  const free = action.free ?? {};
  const named = namedBy([action.post ?? []].flat());
  const asked = new Set();
  const loose = new Map();
  let rejected = 0;
  let most = 0; // the most other values any one field was asked about
  let done = 0;
  for (const { at, param, next } of book.list) {
    const before = states[at];
    done += 1;
    if ((done & 7) === 0) progress(() => 'asking which fields ' + action.name + ' pins, ' + done + ' of ' + book.list.length + ' transitions');
    // A result that a postcondition or an invariant already rejects is reported by that check. Putting another value in it says nothing more.
    if (noticed(action, before, next, param)) { rejected += 1; continue; }
    for (const field of new Set([...Object.keys(before), ...Object.keys(next)])) {
      if (canon(before[field]) === canon(next[field]) || Object.hasOwn(free, field)) continue;
      asked.add(field);
      if (loose.has(field)) continue;
      const alternatives = others(field, next[field], named);
      most = Math.max(most, alternatives.length);
      for (const other of alternatives) {
        if (!noticed(action, before, { ...next, [field]: structuredClone(other) }, param)) {
          loose.set(field, { at, label: labelOf(action, param), was: next[field], other });
          break;
        }
      }
    }
  }
  if (loose.size) {
    const found = [...loose];
    const shown = found.slice(0, 3);
    const names = english(shown.map(([field]) => field)) + (found.length > 3 ? ' and ' + (found.length - 3) + (found.length === 4 ? ' more field' : ' more fields') : '');
    const detail = shown.map(([field, at]) => 'after ' + at.label + ' ' + field + ' is ' + say(at.was) + ' and ' + say(at.other) + ' would pass too').join('; ');
    fail('pinned:' + action.name, 'nothing says what ' + names + (found.length === 1 ? ' is' : ' are') + ' after ' + action.name + ': ' + detail + '. Add a postcondition clause for ' + (found.length === 1 ? 'it' : 'them') + ', name the field under free with the reason, or write pinned on the step when all it does is build the input that the invariants judge', shown[0][1].at, shown[0][1].label);
    return;
  }
  const where = book.total > book.list.length ? ' on ' + book.list.length + ' of ' + book.total + ' transitions' : '';
  // Said on every pass, because a pass here is a sample. The values of a field that the model holds more of than the pool does are said to be cut.
  const cut = [...asked].filter((field) => poolCut.has(field));
  const sample = '. Each was asked against up to ' + most + ' other values, a sample and not a proof' + (cut.length ? ', and the model holds more values of ' + english(cut) + ' than the ' + POOL + ' it was asked with' : '');
  entry.note = asked.size ? [...asked].join(', ') + ' pinned' + where + sample : rejected ? 'every transition was already rejected by a postcondition or an invariant, so no field was asked about' : 'the step changes no field';
}
if (fielded) for (const action of model.actions) checkPinned(action);
for (const action of model.actions) if (action.params) checkValues(action);

// Liveness. Strong fairness: a run that avoids to forever must end in a closed set of states that all avoid to.
function components(allowed) {
  const index = new Array(states.length).fill(-1);
  const low = new Array(states.length).fill(0);
  const onStack = new Array(states.length).fill(false);
  const comp = new Array(states.length).fill(-1);
  const stack = [];
  const comps = [];
  let counter = 0;
  for (let root = 0; root < states.length; root += 1) {
    if (!allowed(root) || index[root] !== -1) continue;
    index[root] = low[root] = counter; counter += 1;
    stack.push(root);
    onStack[root] = true;
    const work = [[root, 0]];
    while (work.length) {
      const frame = work[work.length - 1];
      const v = frame[0];
      if (frame[1] < out[v].length) {
        const w = out[v][frame[1]][1];
        frame[1] += 1;
        if (!allowed(w)) continue;
        if (index[w] === -1) {
          index[w] = low[w] = counter; counter += 1;
          stack.push(w);
          onStack[w] = true;
          work.push([w, 0]);
        } else if (onStack[w]) low[v] = Math.min(low[v], index[w]);
      } else {
        work.pop();
        if (work.length) { const u = work[work.length - 1][0]; low[u] = Math.min(low[u], low[v]); }
        if (low[v] === index[v]) {
          const members = [];
          let w;
          do { w = stack.pop(); onStack[w] = false; comp[w] = comps.length; members.push(w); } while (w !== v);
          comps.push(members);
        }
      }
    }
  }
  return { comp, comps };
}

const reverse = states.map(() => []);
states.forEach((_, i) => { for (const [, j] of out[i]) if (j >= 0) reverse[j].push(i); });
let fullGraph = null;

function checkLiveness(property) {
  const name = 'live:' + property.name;
  const entry = register(name);
  if (!exhaustive) { entry.ok = false; entry.message = 'not decided. The exploration stopped at a bound, so a state that looks stuck may only be unexplored. Raise MAX_STATES and MAX_DEPTH, or shrink the model'; entry.labels = []; entry.at = null; return; }
  const asked = (which, state) => {
    try { return Boolean(property[which](state)); } catch (error) { return cannotRead(`the liveness property ${property.name}: ${which} threw on ${say(state)}: ${why(error)}`); }
  };
  const goal = states.map((state) => asked('to', state));
  const from = states.map((state) => asked('from', state));
  const starts = from.map((isFrom, i) => isFrom && !goal[i]);
  const count = from.filter(Boolean).length;
  entry.count = count;
  if (count === 0) { entry.ok = false; entry.message = 'vacuous. No reachable state satisfies from, so nothing was checked'; entry.labels = []; entry.at = null; return; }
  const seeds = new Set();
  if ((property.fairness ?? 'strong') === 'strong') {
    fullGraph ??= components(() => true);
    fullGraph.comps.forEach((members, id) => {
      const closed = members.every((v) => out[v].every(([, w]) => fullGraph.comp[w] === id));
      if (closed && members.every((v) => !goal[v])) for (const v of members) seeds.add(v);
    });
  } else {
    const { comps } = components((v) => !goal[v]);
    comps.forEach((members) => {
      const loops = members.length > 1 || out[members[0]].some(([, w]) => w === members[0]);
      if (loops) for (const v of members) seeds.add(v);
    });
    states.forEach((_, v) => { if (!goal[v] && out[v].length === 0) seeds.add(v); });
  }
  // Every state that can reach a seed without passing through to.
  const doomed = new Set(seeds);
  const queue = [...seeds];
  while (queue.length) {
    const v = queue.shift();
    for (const u of reverse[v]) if (!goal[u] && !doomed.has(u)) { doomed.add(u); queue.push(u); }
  }
  const bad = starts.findIndex((isStart, i) => isStart && doomed.has(i));
  if (bad === -1) return;
  // The way from the bad state into the trap, staying away from to.
  const via = new Map([[bad, null]]);
  const walk = [bad];
  let trapped = seeds.has(bad) ? bad : -1;
  for (let at = 0; at < walk.length && trapped === -1; at += 1) {
    for (const [label, w] of out[walk[at]]) {
      if (goal[w] || via.has(w)) continue;
      via.set(w, [walk[at], label]);
      walk.push(w);
      if (seeds.has(w)) { trapped = w; break; }
    }
  }
  const tail = [];
  for (let at = trapped; via.get(at); at = via.get(at)[0]) tail.unshift(via.get(at)[1]);
  entry.ok = false;
  entry.message = 'from ' + say(states[bad]) + ' the run can stay away from to forever. It gets stuck at ' + say(states[trapped]);
  entry.labels = [...pathTo(bad), ...tail];
  entry.at = trapped;
}
for (const property of model.liveness ?? []) checkLiveness(property);

const level = exhaustive ? 'exhaustive' : 'bounded';
const deepest = depths.reduce((most, depth) => Math.max(most, depth), 0);
const describe = (name, entry) => {
  if (!entry.ok) {
    const trace = entry.labels?.length ? ' Steps: ' + entry.labels.join(', ') + '.' : '';
    const more = entry.more ? ' (and ' + entry.more + ' more)' : '';
    return entry.message + more + '.' + trace;
  }
  if (name.startsWith('inv:')) return entry.count + ' states checked, ' + level;
  if (name.startsWith('guard:')) {
    const style = refusalOf(model.actions.find((action) => 'guard:' + action.name === name));
    const how = style === 'throw' ? ', every refusal an error' : style === 'unchanged' ? ', every refusal the state back as it was' : '';
    return entry.count + ' enabled and refused cases agree with the implementation' + how + ', ' + level;
  }
  if (name.startsWith('post:')) return entry.count + ' transitions checked, ' + level;
  if (name.startsWith('values:') || name.startsWith('pinned:')) return entry.note ?? 'ok';
  if (name === 'pure') return 'no apply changed its input';
  if (name === 'deadlock') return 'every state has a step or is a stopping point, ' + level;
  if (name === 'coverage') return exhaustive ? 'every step was possible somewhere, ' + fired.size + ' of ' + model.actions.length : fired.size + ' of ' + model.actions.length + ' steps reached so far. Not decided on a bounded search';
  if (name.startsWith('live:')) return 'holds from ' + entry.count + ' states under ' + ((model.liveness.find((p) => 'live:' + p.name === name).fairness ?? 'strong')) + ' fairness, exhaustive';
  return 'ok';
};
// pinned asks about a sample of values, so its level is sampled in a search that is exhaustive, and bounded in one that is not.
const levelOf = (name) => (name.startsWith('live:') ? level : !exhaustive ? 'bounded' : name.startsWith('pinned:') ? 'sampled' : level);
const checks = [...results].map(([name, entry]) => ({ name, ok: entry.ok, level: levelOf(name), detail: describe(name, entry) }));

// Every opt-out is printed with its reason, next to the assumptions, so a reader sees what the model chose not to be asked.
const optOuts = [];
if (model.pinned !== undefined) optOuts.push('the model is not asked which fields its steps pin: ' + model.pinned);
for (const action of model.actions) {
  if (action.pinned !== undefined) optOuts.push(action.name + ' is not asked which fields it pins: ' + action.pinned);
  if (action.leavesOut !== undefined) optOuts.push(action.name + ' is not tried with every kind of value: ' + action.leavesOut);
  for (const [field, why] of Object.entries(action.free ?? {})) optOuts.push(action.name + ' may set ' + field + ' to anything the invariants allow: ' + why);
  if (action.refuses === false) optOuts.push(action.name + ' is not checked for refusing what pre forbids');
}
const assumptions = [...(model.assumptions ?? []), ...optOuts];

// Which limit ended the search, in words. The first sentence of a bounded search always starts with "The exploration stopped".
const stoppedText = [];
if (stoppedBy.has('states') || stoppedBy.has('depth')) stoppedText.push('The exploration stopped at ' + (Number.isFinite(MAX_DEPTH) ? MAX_STATES + ' states or depth ' + MAX_DEPTH : MAX_STATES + ' states') + '.');
if (stoppedBy.has('off-model')) stoppedText.push((stoppedText.length ? 'It also stopped' : 'The exploration stopped') + ' after following ' + MAX_OFF_MODEL + ' states that exist only because the code accepted a step the model forbids (MAX_OFF_MODEL).');

if (process.argv.includes('--json')) {
  console.log(JSON.stringify({ model: model.name, engine: ENGINE_VERSION, exhaustive, stoppedBy: [...stoppedBy], states: states.length, transitions, depth: deepest, assumptions, checks }, null, 2));
} else {
  console.log('Model ' + model.name + '. ' + states.length + ' states, ' + transitions + ' transitions, deepest path ' + deepest + '.');
  console.log(exhaustive
    ? 'Exhaustive. Every reachable state was visited, so a pass is a proof for this model and these bounds.'
    : 'BOUNDED. ' + stoppedText.join(' ') + ' A pass means nothing was found in what was visited, not a proof.');
  for (const line of assumptions) console.log('  assumes ' + line);
  for (const check of checks) console.log((check.ok ? 'pass' : 'FAIL') + '  ' + check.name + '. ' + check.detail);
}
process.exitCode = checks.every((check) => check.ok) ? 0 : 1;
