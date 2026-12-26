const assert = require('node:assert/strict');
const {scenarios, matches} = require('../tests/native-editing.js');
for (const scenario of scenarios) {
    const actual = Object.fromEntries(['plain', 'rich', 'other'].map(key => [key, scenario.expected[key][0]]));
    actual.sent = scenario.expected.sent.map(messages => messages[0]);
    actual.start = actual.end = actual.plain.length;
    const trace = (scenario.checkpoints || []).map(text => ({target: 'plain', text}));
    assert(matches(scenario, actual, trace), scenario.name);
    if (trace.length) {
        assert(!matches(scenario, actual, []));
        assert(!matches(scenario, actual, trace.map(row => ({...row, target: 'other'}))));
        if (trace.length > 1) assert(!matches(scenario, actual, [...trace].reverse()));
    }
    if (scenario.caretAtEnd) assert(!matches(scenario, {...actual, start: 0}, trace));
    assert(!matches(scenario, {...actual, other: actual.other + 'lost'}, trace), scenario.name);
    assert(!matches(scenario, {...actual, sent: [...actual.sent, 'duplicate send']}, trace), scenario.name);
}
const draft = scenarios.find(scenario => scenario.name === 'Corrected draft sends once');
assert(!matches(draft, {plain: '', rich: '', other: '', sent: ['recieve ']}));
console.log(`${scenarios.length} native fixture outcome checks passed`);
