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
        if (this._timeout) {
            GLib.Source.remove(this._timeout);
            this._timeout = null;
        }
        this._badge?.destroy();
        this._badge = null;
        this._tint?.destroy();
        this._tint = null;
    }
    Tint(x, y, width, height) {
        return this.Feedback(x, y, width, height, false, '');
    }
    Feedback(x, y, width, height, undo, badge) {
        if (!['', 'HE', 'EN'].includes(badge)) return 'false';
        if (Main.sessionMode.isLocked || Main.sessionMode.isGreeter) return 'false';
        // Fixed labels and colors only. No corrected text crosses D-Bus.
        const frame = global.display.focus_window?.get_frame_rect();
        if (!frame || width < 2 || width > 2404 || height < 2 || height > 200
            || x < frame.x || y < frame.y || x + width > frame.x + frame.width
            || y + height > frame.y + frame.height) return 'false';
        this._clearTint();
        const tint = new St.Widget({x, y, width, height, reactive: false, opacity: 0,
            style: `background-color: ${undo ? '#ffad26' : '#45c6a4'}; border-radius: 4px;`});
        this._tint = tint;
        Main.uiGroup.add_child(tint);
        const animate = St.Settings.get().enable_animations;
        const badgeY = y + height + 21 <= frame.y + frame.height ? y + height + 3 : y - 21;
        if (badge && frame.width >= 30 && badgeY >= frame.y) {
            const left = badge === 'HE' ? x : x + width - 30;
            const label = new St.Label({text: badge, reactive: false, opacity: 225,
                x: Math.max(frame.x, Math.min(left, frame.x + frame.width - 30)), y: badgeY,
                style: 'background-color: #303238; color: white; font-size: 11px; font-weight: bold; padding: 2px 6px; border-radius: 4px;'});
            this._badge = label;
            Main.uiGroup.add_child(label);
            if (animate)
                label.ease({opacity: 0, delay: 240, duration: 360, mode: Clutter.AnimationMode.LINEAR});
        }
        if (!animate) {
            tint.opacity = 61;
            this._timeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 650, () => {
                this._timeout = null;
                this._clearTint();
                return GLib.SOURCE_REMOVE;
            });
            return 'true';
        }
        tint.ease({opacity: 61, duration: 78, mode: Clutter.AnimationMode.LINEAR,
            onComplete: () => {
                if (this._tint !== tint) return;
                tint.ease({opacity: 0, delay: 208, duration: 364, mode: Clutter.AnimationMode.LINEAR,
                    onComplete: () => {
                        if (this._tint === tint) this._clearTint();
                    }});
            }});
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
