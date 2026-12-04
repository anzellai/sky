//go:build !js

// Form submit for the terminal Element view (Ui.form + Ui.onSubmit).

package rt

import (
	"fmt"
	"reflect"
	"strings"
)

// tuiDecodeFormSubmit builds the onSubmit Msg from the submitted fields.
//
// The handler is a plain Msg (returned as is) or a constructor taking the
// form record. Each record field is filled from the control with the same
// name (the Sky field name, case-insensitive) and converted to the field's
// type by the shared decoder (form_decode.go): a String with no control is "",
// a Bool with none is False (an unchecked box), a Maybe with none is Nothing,
// and a missing or unparsable number is an error — never a silent 0.
//
// The typed codegen usually wraps the constructor as `func(any) any` that
// narrows its argument to the record (`rt.Coerce[Rec](arg)`), so the
// parameter type does not name the record. Such a handler gets the fields as
// FormFields, exactly as on Sky.Live (live_core.go decodeMsgArg): its
// narrowing decodes FormFields with the shared strict form decoder
// (rt.go narrowMapToStruct -> mustDecodeFormRecord), and a field that does not
// decode is returned as the form error.
func tuiDecodeFormSubmit(handler any, fields map[string]string) (any, error) {
	StackGuard()
	if handler == nil {
		return nil, nil
	}
	if !isFunc(handler) {
		return handler, nil
	}
	rv := reflect.ValueOf(handler)
	if rv.Kind() != reflect.Func || rv.Type().NumIn() == 0 {
		return sky_call(handler, nil), nil
	}
	pt := rv.Type().In(0)
	switch pt.Kind() {
	case reflect.Struct:
		// A `Dict String String` handler: the fields as a Dict.
		if isSkyDictType(pt) {
			m := make(map[string]any, len(fields))
			for k, v := range fields {
				m[k] = v
			}
			arg := narrowToSkyDict(reflect.ValueOf(m), pt)
			if !arg.IsValid() {
				return nil, fmt.Errorf("the onSubmit handler takes %s; a form submits String fields", pt)
			}
			return rv.Call([]reflect.Value{arg})[0].Interface(), nil
		}
		rec, err := tuiBuildFormRecord(pt, fields)
		if err != nil {
			return nil, err
		}
		return rv.Call([]reflect.Value{rec})[0].Interface(), nil
	case reflect.Map:
		if pt.Key().Kind() != reflect.String || pt.Elem().Kind() != reflect.String {
			return nil, fmt.Errorf("the onSubmit handler takes %s; a form submits String fields", pt)
		}
		m := reflect.MakeMapWithSize(pt, len(fields))
		for k, v := range fields {
			m.SetMapIndex(reflect.ValueOf(k).Convert(pt.Key()), reflect.ValueOf(v).Convert(pt.Elem()))
		}
		return rv.Call([]reflect.Value{m})[0].Interface(), nil
	case reflect.Interface:
		ff := make(map[string]any, len(fields))
		for k, v := range fields {
			ff[k] = v
		}
		return tuiCallFormHandler(handler, NewFormFields(ff))
	}
	return nil, fmt.Errorf("the onSubmit handler takes %s; a form submits a record of String / Int / Float / Bool fields", pt)
}

// tuiCallFormHandler calls an erased form handler with FormFields and
// returns a field its narrowing cannot decode as the form error.
func tuiCallFormHandler(handler any, arg FormFields) (msg any, err error) {
	defer func() {
		if r := recover(); r != nil {
			if fe, ok := asFormDecodeError(r); ok {
				msg, err = nil, fe
				return
			}
			panic(r)
		}
	}()
	return sky_call(handler, arg), nil
}

// tuiFormFieldName is the Sky field name of a record field: the `sky` tag's
// name when present, else the Go name with a lower-case first letter.
func tuiFormFieldName(sf reflect.StructField) string {
	if tag, ok := sf.Tag.Lookup("sky"); ok {
		if name := strings.SplitN(tag, ",", 2)[0]; name != "" {
			return name
		}
	}
	return strings.ToLower(sf.Name[:1]) + sf.Name[1:]
}

func tuiBuildFormRecord(pt reflect.Type, fields map[string]string) (reflect.Value, error) {
	// One decoder for every target (form_decode.go): the same record rules on
	// Sky.Live, Sky.Spa and the terminal, Maybe fields included. A String field
	// with no control is ""; a missing or unparsable number is an error.
	ff := make(FormFields, len(fields))
	for k, v := range fields {
		ff[k] = v
	}
	return decodeFormRecord(ff, pt)
}
