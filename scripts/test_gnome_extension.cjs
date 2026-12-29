const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
let activated = [];
const english = {index: 0, type: 'xkb', id: 'us', activate: value => activated.push(value)};
const ime = {index: 1, type: 'ibus', id: 'mozc', activate: () => {throw Error('IME must not switch');}};
const hebrew = {index: 2, type: 'xkb', id: 'il', activate: value => activated.push(value)};
const manager = {inputSources: {2: hebrew, 0: english, 1: ime}, currentSource: hebrew};
const Main = {sessionMode: {isLocked: false, isGreeter: false}};
const context = vm.createContext({Extension: class {}, Main, Keyboard: {getInputSourceManager: () => manager}});
const source = fs.readFileSync('integrations/gnome/recast@orisupino/extension.js', 'utf8')
    .replace(/^import .*;\n/gm, '').replace('export default class', 'class');
vm.runInContext(source + '\nglobalThis.extension = new ReCast();', context);
const extension = context.extension;
assert.deepEqual(JSON.parse(extension.Snapshot()), {names: ['us', 'ibus:mozc', 'il'], current: 2});
assert.equal(extension.Switch(1), 'false');
assert.equal(extension.Switch(3), 'false');
assert.equal(extension.Switch(2), 'true');
assert.deepEqual(activated, [true]);
const actors = [];
Main.uiGroup = {add_child: actor => actors.push(actor)};
context.global = {display: {focus_window: {get_frame_rect: () => ({x: 10, y: 10, width: 600, height: 400})}}};
context.Clutter = {AnimationMode: {LINEAR: 0}};
context.St = {Settings: {get: () => ({enable_animations: true})}, Widget: class {
    constructor(props) { Object.assign(this, props); }
    ease(props) { this.transition = props; }
    destroy() { this.destroyed = true; }
}};
assert.equal(extension.Tint(0, 50, 70, 20), 'false');
assert.equal(extension.Tint(20, 50, 70, 20), 'true');
assert.equal(actors[0].reactive, false);
assert.equal(actors[0].transition.duration, 78);
actors[0].transition.onComplete();
assert.equal(actors[0].transition.delay + actors[0].transition.duration, 572);
assert.equal(extension.Tint(90, 50, 70, 20), 'true');
assert.equal(actors[0].destroyed, true);
actors[0].transition.onComplete();
assert.equal(actors[1].destroyed, undefined);
actors[1].transition.onComplete();
actors[1].transition.onComplete();
assert.equal(actors[1].destroyed, true);
context.St.Label = context.St.Widget;
assert.equal(extension.Feedback(90, 50, 70, 20, true, 'other'), 'false');
assert.equal(extension.Feedback(90, 50, 70, 20, true, 'EN'), 'true');
assert.match(actors[2].style, /#ffad26/);
assert.equal(actors[3].text, 'EN');
assert.equal(actors[3].transition.delay + actors[3].transition.duration, 600);
extension._clearTint();
assert.equal(actors[3].destroyed, true);
let timeout;
context.St.Settings.get = () => ({enable_animations: false});
context.GLib = {
    timeout_add: (_, ms, callback) => { assert.equal(ms, 650); timeout = callback; return 7; },
    Source: {remove: id => { assert.equal(id, 7); timeout = null; }},
    SOURCE_REMOVE: false,
};
assert.equal(extension.Feedback(90, 385, 70, 20, false, 'HE'), 'true');
assert.equal(actors[4].opacity, 61);
assert.equal(actors[4].transition, undefined);
assert.equal(actors[5].y, 364);
assert.equal(timeout(), false);
assert.equal(actors[4].destroyed, true);
assert.equal(actors[5].destroyed, true);
extension.Tint(90, 50, 70, 20);
extension._clearTint();
assert.equal(timeout, null);
Main.sessionMode.isLocked = true;
assert.equal(extension.Tint(20, 50, 70, 20), 'false');
assert.equal(extension.Snapshot(), 'null');
assert.equal(extension.Switch(0), 'false');
assert.deepEqual(activated, [true]);
console.log('GNOME protocol: ordering, IME, invalid index, and lock guards passed');
