import Clutter from 'gi://Clutter';
import St from 'gi://St';
import Gio from 'gi://Gio';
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
        this._tint?.destroy();
        this._tint = null;
    }
    Tint(x, y, width, height) {
        if (Main.sessionMode.isLocked || Main.sessionMode.isGreeter) return 'false';
        // Only a fixed, noninteractive color inside the focused window. The
        // helper sends screen geometry alone, never the corrected text.
        const frame = global.display.focus_window?.get_frame_rect();
        if (!frame || width < 2 || width > 2404 || height < 2 || height > 200
            || x < frame.x || y < frame.y || x + width > frame.x + frame.width
            || y + height > frame.y + frame.height) return 'false';
        this._clearTint();
        const tint = new St.Widget({x, y, width, height, reactive: false, opacity: 0,
            style: 'background-color: #45c6a4; border-radius: 4px;'});
        this._tint = tint;
        Main.uiGroup.add_child(tint);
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
