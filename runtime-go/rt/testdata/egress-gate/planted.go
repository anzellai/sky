// Planted egress-gate violations: TestEgressGateFalsifier requires the gate
// to report each one. Never built (testdata).
package planted

import (
	"net"
	nh "net/http"

	"github.com/coder/websocket"
)

var c = &nh.Client{}

var tr = nh.Transport{}

var d = &net.Dialer{}

var dc = nh.DefaultClient

var dt = nh.DefaultTransport

var wo = &websocket.DialOptions{}
