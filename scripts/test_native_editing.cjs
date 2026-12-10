const assert = require('node:assert/strict');
const {scenarios, matches} = require('../tests/native-editing.js');
for (const scenario of scenarios) {
    const actual = Object.fromEntries(['plain', 'rich', 'other'].map(key => [key, scenario.expected[key][0]]));
    actual.sent = scenario.expected.sent.map(messages => messages[0]);
    assert(matches(scenario, actual), scenario.name);
    assert(!matches(scenario, {...actual, other: actual.other + 'lost'}), scenario.name);
    assert(!matches(scenario, {...actual, sent: [...actual.sent, 'duplicate send']}), scenario.name);
}
const draft = scenarios.find(scenario => scenario.name === 'Corrected draft sends once');
assert(!matches(draft, {plain: '', rich: '', other: '', sent: ['recieve ']}));
console.log(`${scenarios.length} native fixture outcome checks passed`);
