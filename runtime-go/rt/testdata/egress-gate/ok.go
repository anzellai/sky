// A clean fixture: the egress gate must report nothing here.
package planted

import (
	"net/http"

	"github.com/coder/websocket"
)

var client *http.Client

var ok = &websocket.DialOptions{HTTPClient: client}
