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
    remove_all_transitions() { this.transition = undefined; }
    get_preferred_width() { return [0, 82]; }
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
context.St.Settings.get = () => ({enable_animations: true});
assert.equal(extension.Spans([]), 'false');
assert.equal(extension.Spans([[20, 50, 10, 20], [700, 50, 10, 20]]), 'false');
assert.equal(extension.Spans([[20, 50, 10, 20], [80, 50, 10, 20]]), 'true');
const spans = actors.slice(-2);
assert.ok(spans.every(actor => !actor.reactive && !actor.destroyed));
extension.Fade();
assert.ok(spans.every(actor => actor.transition.duration === 64));
spans[0].transition.onComplete();
assert.ok(spans.every(actor => actor.destroyed));

// The public badge method remains restricted. A preview needs a readable
// one-shot handle, unexpired gesture, unchanged window and plain text.
let deliver, answer;
context.TextDecoder = TextDecoder;
context.GLib.get_monotonic_time = () => 1000;
context.GLib.timeout_add = (_, ms, callback) => {
    assert.ok(ms > 0 && ms <= 500);
    timeout = callback;
    return 7;
};
context.GLib.Variant = class {
    constructor(type, [value]) { assert.equal(type, '(s)'); this.value = value; }
};
context.Gio = {
    Cancellable: class { cancel() { this.cancelled = true; } },
    UnixInputStream: class {
        can_poll() { return true; }
        is_readable() { return true; }
        read_bytes_async(n, _, cancel, callback) {
            assert.equal(n, 257);
            deliver = text => callback(this, text);
        }
        read_bytes_finish(text) { return {get_data: () => Buffer.from(text)}; }
        close() {}
    },
};
const invocation = {
    get_message: () => ({get_unix_fd_list: () => ({get_length: () => 1, get: () => 3})}),
    return_value: result => { answer = result.value; },
};
const preview = () => extension.UndoPreviewAsync([15, 100, 70, 20, 0, 450], invocation);
preview();
deliver('תודדה');
assert.equal(answer, 'true');
assert.equal(actors.at(-1).text, 'תודדה');
assert.equal(actors.at(-1).x, 10);
assert.equal(actors.at(-1).reactive, false);
assert.equal(actors.at(-1).transition.duration + actors.at(-1).transition.delay, 450);
extension.Fade();
actors.at(-1).transition.onComplete();
assert.equal(actors.at(-1).destroyed, true);
preview();
extension.Fade();
deliver('recieve');
assert.equal(answer, 'false');
preview();
deliver('line\nbreak');
assert.equal(answer, 'false');
preview();
context.global.display.focus_window = {...context.global.display.focus_window};
deliver('recieve');
assert.equal(answer, 'false');
preview();
timeout();
deliver('recieve');
assert.equal(answer, 'false');
Main.sessionMode.isLocked = true;
assert.equal(extension.Tint(20, 50, 70, 20), 'false');
assert.equal(extension.Snapshot(), 'null');
assert.equal(extension.Switch(0), 'false');
assert.deepEqual(activated, [true]);
console.log('GNOME layout, correction spans, preview lifetime, focus, fade and lock guards passed');
