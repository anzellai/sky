//go:build js

package rt

import "syscall/js"

// The two entry points rt/htmlsinkwasm drives to run the HTML sink attack
// table (html_sink_test.go) through the Sky.Spa client's real DOM renderer
// in Go's js/wasm build. They are the paths a Sky.Spa view takes: a view
// becomes a VNode (HtmlToVNode, where names are checked), the first render
// builds the DOM (spaMount), and every later render applies the shared diff
// (spaApplyPatches). Nothing in a Sky program calls them.

// SpaMountHtmlForTesting renders a Sky Html value into mount as the client's
// first render does, and returns the tree it rendered.
func SpaMountHtmlForTesting(mount js.Value, view any) VNode {
	vn := HtmlToVNode(view)
	assignSkyIDs(&vn, "r")
	spaMount(mount, vn)
	return vn
}

// SpaPatchHtmlForTesting renders view over the tree old already in the DOM,
// through the diff and the patch applier, and returns the targets the applier
// could not find.
func SpaPatchHtmlForTesting(old VNode, view any) []string {
	vn := HtmlToVNode(view)
	assignSkyIDs(&vn, "r")
	return spaApplyPatches(diffTrees(&old, &vn, nil), &old, &vn)
}
