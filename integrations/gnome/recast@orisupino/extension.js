import Clutter from 'gi://Clutter';
import St from 'gi://St';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Keyboard from 'resource:///org/gnome/shell/ui/status/keyboard.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const XML = `<node><interface name="org.recast.Gnome">
<method name="Snapshot"><arg type="s" direction="out"/></method>
<method name="Switch"><arg type="u" direction="in"/><arg type="s" direction="out"/></method>
<method name="Tint">
<arg type="i" direction="in"/><arg type="i" direction="in"/>
<arg type="i" direction="in"/><arg type="i" direction="in"/>
<arg type="s" direction="out"/>
</method>
<method name="Feedback">
<arg type="i" direction="in"/><arg type="i" direction="in"/>
<arg type="i" direction="in"/><arg type="i" direction="in"/>
<arg type="b" direction="in"/><arg type="s" direction="in"/>
<arg type="s" direction="out"/>
</method>
<method name="Spans"><arg type="a(iiii)" direction="in"/><arg type="s" direction="out"/></method>
<method name="Fade"><arg type="s" direction="out"/></method>
<method name="UndoPreview">
<arg type="i" direction="in"/><arg type="i" direction="in"/>
<arg type="i" direction="in"/><arg type="i" direction="in"/>
<arg type="h" direction="in"/><arg type="u" direction="in"/>
<arg type="s" direction="out"/>
</method>
</interface></node>`;

export default class ReCast extends Extension {
    enable() {
        this._object = Gio.DBusExportedObject.wrapJSObject(XML, this);
        this._object.export(Gio.DBus.session, '/org/recast/Gnome');
        this._owner = Gio.bus_own_name_on_connection(Gio.DBus.session, 'org.recast.Gnome',
            Gio.BusNameOwnerFlags.NONE, null, null);
    }
    disable() {
        this._clearTint();
        if (this._owner) Gio.bus_unown_name(this._owner);
        this._owner = null;
        this._object?.unexport();
        this._object = null;
    }
    _clearTint() {
        this._reading?.cancel();
        this._reading = null;
        if (this._timeout) {
            GLib.Source.remove(this._timeout);
            this._timeout = null;
        }
        for (const actor of this._actors ?? []) actor.destroy();
        this._actors = [];
    }
    Fade() {
        const actors = this._actors;
        if (!actors?.length || !St.Settings.get().enable_animations) {
            this._clearTint();
            return 'true';
        }
        for (const actor of actors) {
            actor.remove_all_transitions();
            actor.ease({opacity: 0, duration: 64, mode: Clutter.AnimationMode.LINEAR,
                onComplete: () => {
                    if (this._actors === actors) this._clearTint();
                }});
        }
        return 'true';
    }
    Tint(x, y, width, height) {
        return this.Feedback(x, y, width, height, false, '');
    }
    Feedback(x, y, width, height, undo, badge) {
        if (!['', 'HE', 'EN'].includes(badge)) return 'false';
        return this._show([[x, y, width, height]], undo, badge);
    }
    Spans(rects) {
        return this._show(rects, false, '');
    }
    _frame(rects) {
        if (Main.sessionMode.isLocked || Main.sessionMode.isGreeter) return null;
        const frame = global.display.focus_window?.get_frame_rect();
        if (!frame || !rects.length || rects.length > 64) return null;
        for (const [x, y, width, height] of rects) {
            if (width < 2 || width > 2404 || height < 2 || height > 200
                || x < frame.x || y < frame.y || x + width > frame.x + frame.width
                || y + height > frame.y + frame.height) return null;
        }
        return frame;
    }
    UndoPreviewAsync([x, y, width, height, handle, ms], invocation) {
        // Only read an already-ready pipe. Never wait for input on the Shell
        // thread, accept markup or log the original word.
        const reply = value => invocation.return_value(new GLib.Variant('(s)', [value]));
        const rects = [[x, y, width, height]];
        if (!this._frame(rects) || ms <= 0 || ms > 500) return reply('false');
        const focus = global.display.focus_window;
        const expires = GLib.get_monotonic_time() + ms * 1000;
        try {
            const fds = invocation.get_message().get_unix_fd_list();
            if (!fds || handle !== 0 || fds.get_length() !== 1) return reply('false');
            const stream = new Gio.UnixInputStream({fd: fds.get(handle), close_fd: true});
            if (!stream.can_poll() || !stream.is_readable()) {
                stream.close(null);
                return reply('false');
            }
            this._clearTint();
            const cancel = new Gio.Cancellable();
            this._reading = cancel;
            this._timeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
                this._timeout = null;
                this._clearTint();
                return GLib.SOURCE_REMOVE;
            });
            stream.read_bytes_async(257, GLib.PRIORITY_DEFAULT, cancel, (input, result) => {
                let shown = 'false';
                try {
                    const bytes = input.read_bytes_finish(result).get_data();
                    const word = new TextDecoder('utf-8', {fatal: true}).decode(bytes);
                    const left = Math.floor((expires - GLib.get_monotonic_time()) / 1000);
                    if (this._reading === cancel && focus === global.display.focus_window
                        && left > 0 && /^[ -~א-ת]{1,64}$/u.test(word)) {
                        this._reading = null;
                        shown = this._show(rects, true, word, left);
                    }
                } catch {
                    // Cancelled, expired or invalid input.
                } finally {
                    input.close(null);
                    reply(shown);
                }
            });
        } catch {
            reply('false');
        }
    }
    _show(rects, undo, badge, previewMs = 0) {
        const frame = this._frame(rects);
        if (!frame) return 'false';
        this._clearTint();
        const actors = this._actors;
        const animate = St.Settings.get().enable_animations;
        const duration = previewMs || 650;
        const clear = () => {
            if (this._actors === actors) this._clearTint();
        };
        for (const [x, y, width, height] of rects) {
            const tint = new St.Widget({x, y, width, height, reactive: false, opacity: 0,
                style: `background-color: ${undo ? '#ffad26' : '#45c6a4'}; border-radius: 4px;`});
            actors.push(tint);
            Main.uiGroup.add_child(tint);
            if (!animate) {
                tint.opacity = 61;
                continue;
            }
            tint.ease({opacity: 61, duration: Math.round(.12 * duration), mode: Clutter.AnimationMode.LINEAR,
                onComplete: () => {
                    if (this._actors !== actors) return;
                    tint.ease({opacity: 0, delay: Math.round(.32 * duration), duration: Math.round(.56 * duration),
                        mode: Clutter.AnimationMode.LINEAR, onComplete: clear});
                }});
        }
        const [x, y, width, height] = rects[0];
        const badgeY = y + height + 21 <= frame.y + frame.height ? y + height + 3 : y - 21;
        if (badge && frame.width >= 30 && badgeY >= frame.y) {
            const color = previewMs ? '#ffd488' : 'white';
            const label = new St.Label({text: badge, reactive: false, opacity: 225, y: badgeY,
                style: `background-color: #303238; color: ${color}; font-size: 11px; font-weight: bold; padding: 2px 6px; border-radius: 4px;`});
            actors.push(label);
            Main.uiGroup.add_child(label);
            const size = previewMs ? Math.min(frame.width, 480, label.get_preferred_width(-1)[1]) : 30;
            const left = badge === 'HE' ? x : x + width - size;
            label.width = size;
            label.x = Math.max(frame.x, Math.min(left, frame.x + frame.width - size));
            const lifetime = Math.min(duration, 600);
            if (animate)
                label.ease({opacity: 0, delay: .4 * lifetime, duration: .6 * lifetime, mode: Clutter.AnimationMode.LINEAR});
        }
        if (!animate || previewMs) {
            this._timeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, duration, () => {
                this._timeout = null;
                clear();
                return GLib.SOURCE_REMOVE;
            });
        }
        return 'true';
    }
    Snapshot() {
        if (Main.sessionMode.isLocked || Main.sessionMode.isGreeter) return 'null';
        const manager = Keyboard.getInputSourceManager();
        const sources = Object.values(manager.inputSources).sort((a, b) => a.index - b.index);
        return JSON.stringify({
            names: sources.map(source => source.type === 'xkb' ? source.id : `ibus:${source.id}`),
            current: sources.indexOf(manager.currentSource),
        });
    }
    Switch(index) {
        if (Main.sessionMode.isLocked || Main.sessionMode.isGreeter) return 'false';
        const sources = Object.values(Keyboard.getInputSourceManager().inputSources)
            .sort((a, b) => a.index - b.index);
        const source = sources[index];
        if (!source || source.type !== 'xkb') return 'false';
        source.activate(true);
        return 'true';
    }
}
