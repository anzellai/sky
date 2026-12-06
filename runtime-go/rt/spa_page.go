//go:build !js

// spa_page.go — the keys and the page token of Sky.Spa signed values
// (v0.33.0, docs/skyspa/auto-split.md §30).
//
// Keys. K_tag and K_page come from the Sky.Spa session secret (the one
// resolution of spa_session_secret.go: SKY_SPA_SESSION_SECRET, else the key
// minted and kept in the data dir) by HKDF-SHA256 with the info strings
// "sky-spa/tag/v1" and "sky-spa/page/v1". No new setting: replicas that
// share the session secret share the keys.
//
// The build id. 16 bytes of SHA-256 over the wire-schema hash and the
// generated source table: a tag from a build with another table is refused,
// so an open page re-seeds once after such a deploy.
//
// The page token. The server mints one per page: in the server-rendered
// document, or, when a request comes with no token and carries no signed
// value (the init RPC of a page with no server render), in that answer.
// Every answer reissues it. The client keeps it in memory only.
//
//	token = base64url( pageId (16) || V (u64) || issuedAt (u32, unix s) || MAC (16) )
//	MAC   = HMAC-SHA256(K_page, "sky-spa-page/1" || buildId || u16 len(sid) || sid
//	                    || pageId || V || issuedAt) truncated to 16 bytes
//
// The session id is not in the token: the MAC binds it, and the server
// checks the token against the request's own signed session. So a sign-in,
// a sign-out or a change of account makes every token and tag of the page
// stale: the page re-seeds.

package rt

import (
	"crypto/hkdf"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"hash"
	"sync"
	"time"
)

// spaPageTokenTTL is how long a page token is accepted after it was issued.
const spaPageTokenTTL = 24 * time.Hour

// spaPageTokenLen is the token's length in bytes, before base64.
const spaPageTokenLen = 16 + 8 + 4 + 16

const spaPageDomain = "sky-spa-page/1"

// spaTrustKeys is the process's tag and page keys and build id.
type spaTrustKeys struct {
	tagKey, pageKey []byte
	buildID         [16]byte
	// tagMACs pools keyed HMACs of tagKey (spaTagMACWith).
	tagMACs sync.Pool
}

var (
	spaTrustKeysMu  sync.RWMutex
	spaTrustKeysVal *spaTrustKeys
)

// spaDeriveTrustKeys derives the two keys from the session secret's bytes.
func spaDeriveTrustKeys(secret []byte, buildID [16]byte) (*spaTrustKeys, error) {
	StackGuard()
	tag, err := hkdf.Key(sha256.New, secret, nil, "sky-spa/tag/v1", 32)
	if err != nil {
		return nil, err
	}
	page, err := hkdf.Key(sha256.New, secret, nil, "sky-spa/page/v1", 32)
	if err != nil {
		return nil, err
	}
	return &spaTrustKeys{tagKey: tag, pageKey: page, buildID: buildID}, nil
}

// spaBuildID is the build id of a wire hash and a source table.
func spaBuildID(wireHash, sourceTable string) [16]byte {
	h := sha256.New()
	h.Write([]byte("sky-spa-build/1\x00"))
	h.Write([]byte(wireHash))
	h.Write([]byte{0})
	h.Write([]byte(sourceTable))
	var out [16]byte
	copy(out[:], h.Sum(nil))
	return out
}

// currentSpaTrustKeys returns the keys set at boot (Spa_trustBoot), or nil.
func currentSpaTrustKeys() *spaTrustKeys {
	spaTrustKeysMu.RLock()
	defer spaTrustKeysMu.RUnlock()
	return spaTrustKeysVal
}

func setSpaTrustKeys(k *spaTrustKeys) func() {
	spaTrustKeysMu.Lock()
	prev := spaTrustKeysVal
	spaTrustKeysVal = k
	spaTrustKeysMu.Unlock()
	return func() {
		spaTrustKeysMu.Lock()
		spaTrustKeysVal = prev
		spaTrustKeysMu.Unlock()
	}
}

// spaPageToken is a decoded page token.
type spaPageToken struct {
	pageID   [16]byte
	v        uint64
	issuedAt uint32
}

func (k *spaTrustKeys) pageMAC(sid string, t spaPageToken) [16]byte {
	StackGuard()
	m := hmac.New(sha256.New, k.pageKey)
	m.Write([]byte(spaPageDomain))
	m.Write(k.buildID[:])
	var n [8]byte
	binary.BigEndian.PutUint16(n[:2], uint16(len(sid)))
	m.Write(n[:2])
	m.Write([]byte(sid))
	m.Write(t.pageID[:])
	binary.BigEndian.PutUint64(n[:], t.v)
	m.Write(n[:])
	binary.BigEndian.PutUint32(n[:4], t.issuedAt)
	m.Write(n[:4])
	var out [16]byte
	copy(out[:], m.Sum(nil))
	return out
}

// mintPageToken encodes a token for sid.
func (k *spaTrustKeys) mintPageToken(sid string, t spaPageToken) string {
	b := make([]byte, 0, spaPageTokenLen)
	b = append(b, t.pageID[:]...)
	b = binary.BigEndian.AppendUint64(b, t.v)
	b = binary.BigEndian.AppendUint32(b, t.issuedAt)
	mac := k.pageMAC(sid, t)
	b = append(b, mac[:]...)
	return base64.RawURLEncoding.EncodeToString(b)
}

var (
	errSpaPageMissing = errors.New("no page token")
	errSpaPageInvalid = errors.New("the page token does not verify")
	errSpaPageExpired = errors.New("the page token expired")
)

// verifyPageToken decodes and checks a token for sid at now.
func (k *spaTrustKeys) verifyPageToken(sid, s string, now time.Time) (spaPageToken, error) {
	if s == "" {
		return spaPageToken{}, errSpaPageMissing
	}
	b, err := base64.RawURLEncoding.DecodeString(s)
	if err != nil || len(b) != spaPageTokenLen {
		return spaPageToken{}, errSpaPageInvalid
	}
	var t spaPageToken
	copy(t.pageID[:], b[:16])
	t.v = binary.BigEndian.Uint64(b[16:24])
	t.issuedAt = binary.BigEndian.Uint32(b[24:28])
	want := k.pageMAC(sid, t)
	if !hmac.Equal(want[:], b[28:]) {
		return spaPageToken{}, errSpaPageInvalid
	}
	issued := time.Unix(int64(t.issuedAt), 0)
	if now.Sub(issued) > spaPageTokenTTL || issued.After(now.Add(5*time.Minute)) {
		return spaPageToken{}, errSpaPageExpired
	}
	return t, nil
}

// newSpaPageID draws a random page id.
func newSpaPageID() [16]byte {
	var id [16]byte
	if _, err := rand.Read(id[:]); err != nil {
		panic("spa page id: crypto/rand failed: " + err.Error())
	}
	return id
}

// tag computes the tag of one value.
func (k *spaTrustKeys) tag(sid string, pageID [16]byte, sourceID uint16, version uint64, root [32]byte) [spaTagLen]byte {
	StackGuard()
	m, _ := k.tagMACs.Get().(hash.Hash)
	if m == nil {
		m = hmac.New(sha256.New, k.tagKey)
	}
	out := spaTagMACWith(m, spaTagInput{
		buildID: k.buildID, sid: sid, pageID: pageID,
		sourceID: sourceID, version: version, root: root,
	})
	k.tagMACs.Put(m)
	return out
}
