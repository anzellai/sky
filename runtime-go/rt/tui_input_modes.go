//go:build !js

package rt

// tui_input_modes.go — mouse and paste for a terminal app (App.withMouse,
// App.withPaste). The App.MouseEvent record, Sky-side:
//
//	type alias MouseEvent =
//	    { action : String -- "press" | "release" | "drag" | "move"
//	                      -- | "scrollUp" | "scrollDown" | "scrollLeft" | "scrollRight"
//	    , button : Int    -- 1 left, 2 middle, 3 right, 0 none (a scroll, a move)
//	    , col : Int       -- 0-based column
//	    , row : Int       -- 0-based row
//	    , shift : Bool
//	    , alt : Bool
//	    , ctrl : Bool
//	    }

import (
	"encoding/json"
	"reflect"
)

// tuiMouseRecord decodes an SGR mouse report (the value tuiDecodeKey gives a
// "mouse" key: "<code>;<col>;<row>:<M|m>") into the MouseEvent fields. The
// code carries the button in bits 0-1, Shift (4), Alt (8), Ctrl (16), motion
// (32) and the wheel (64). ok is false for a report that does not parse.
func tuiMouseRecord(value string) (map[string]any, bool) {
	code, col1, row1, press, ok := parseMouseEvent(value)
	if !ok || code < 0 || col1 < 1 || row1 < 1 {
		return nil, false
	}
	base := code & 3
	action, button := "press", base+1
	switch {
	case code&64 != 0:
		action = [...]string{"scrollUp", "scrollDown", "scrollLeft", "scrollRight"}[base]
		button = 0
	case code&32 != 0:
		action = "drag"
		if base == 3 {
			action, button = "move", 0
		}
	case !press:
		action = "release"
		if base == 3 {
			button = 0 // an X10-style release names no button
		}
	}
	return map[string]any{
		"action": action,
		"button": button,
		"col":    col1 - 1,
		"row":    row1 - 1,
		"shift":  code&4 != 0,
		"alt":    code&8 != 0,
		"ctrl":   code&16 != 0,
	}, true
}

// tuiRecordArg builds the argument a Sky handler expects from a record's
// fields (lower-case Sky names). A typed handler gets its own Go record
// type, filled by name through JSON (field order never matters); an
// untyped one (`\e -> …`, an `any` slot) gets a map with both casings, as
// tuiKeyToSky has always done.
func tuiRecordArg(fn any, fields map[string]any) any {
	rv := reflect.ValueOf(fn)
	if rv.Kind() == reflect.Func && rv.Type().NumIn() > 0 {
		paramT := rv.Type().In(0)
		if paramT.Kind() != reflect.Interface {
			if payload, err := json.Marshal(stackShallow(fields)); err == nil {
				ptr := reflect.New(paramT)
				if err := json.Unmarshal(payload, ptr.Interface()); err == nil {
					return ptr.Elem().Interface()
				}
			}
		}
	}
	out := make(map[string]any, 2*len(fields))
	for k, v := range fields {
		out[k] = v
		if k != "" {
			out[string(k[0]-'a'+'A')+k[1:]] = v
		}
	}
	return out
}

// tuiMouseMsg is the Msg onMouse gives for a mouse key, or nil.
func tuiMouseMsg(onMouse any, ev keyEvent) any {
	if onMouse == nil || ev.kind != "mouse" {
		return nil
	}
	rec, ok := tuiMouseRecord(ev.value)
	if !ok {
		return nil
	}
	return SkyCall(onMouse, tuiRecordArg(onMouse, rec))
}

// tuiPasteText is the text App.withPaste hands the app: line breaks as "\n"
// and tabs kept, every other control character (ESC included, so a paste
// cannot carry an escape sequence into a view that shows it) as '·'.
func tuiPasteText(body string) string {
	out := make([]rune, 0, len(body))
	for _, r := range body {
		switch {
		case r == '\n' || r == '\t':
		case r < 0x20 || r == 0x7f || (r >= 0x80 && r < 0xa0):
			r = '·'
		}
		out = append(out, r)
	}
	return string(out)
}

// tuiPasteMsg is the Msg onPaste gives for a paste key, or nil.
func tuiPasteMsg(onPaste any, ev keyEvent) any {
	if onPaste == nil || ev.kind != "paste" {
		return nil
	}
	return SkyCall(onPaste, tuiPasteText(ev.value))
}
