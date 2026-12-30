package main

import (
	"context"
	crand "crypto/rand"
	"crypto/subtle"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/netip"
	"os"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/client/tailscale/apitype"
	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tailcfg"
	"tailscale.com/tsnet"
)

const (
	// Status codes returned across FFI.
	tcStatusOK         int32 = 0
	tcStatusNeedsLogin int32 = 1
	tcStatusErr        int32 = -1

	// Loopback bridge protocol constants.
	bridgeSecretLen        = 32
	bridgeDialAckByte byte = 0x01
	bridgeMaxAddrLen       = 512

	defaultUpTimeout        = 30 * time.Second
	defaultDialTimeout      = 15 * time.Second
	defaultLocalAPITimeout  = 10 * time.Second
	defaultWhoIsTimeout     = 5 * time.Second
	defaultBridgeAcceptWait = 10 * time.Second
	defaultHandshakeTimeout = 2 * time.Second
	defaultLoopbackDialWait = 5 * time.Second
	bridgeSocketBufBytes    = 256 * 1024
)

var (
	tableMu    sync.RWMutex
	servers    = make(map[int64]*serverEntry)
	listeners  = make(map[int64]*listenerEntry)
	nextHandle atomic.Int64

	copyBufPool = sync.Pool{
		New: func() any {
			b := make([]byte, 64*1024)
			return &b
		},
	}
)

type serverEntry struct {
	handle   int64
	hostname string
	hasAuth  bool
	srv      *tsnet.Server
	ctx      context.Context
	cancel   context.CancelFunc

	// mu serializes Start/Close transitions and listeners membership.
	// tsnet.Server.Close must never be called before or concurrently with Start.
	mu        sync.Mutex
	started   bool
	closed    bool
	listeners map[int64]struct{}
}

type listenerEntry struct {
	handle       int64
	serverHandle int64
	tsLn         net.Listener
	ctx          context.Context
	cancel       context.CancelFunc

	closeOnce sync.Once
}

// JSON DTOs exchanged across C-ABI with Rust.

type statusPeerDTO struct {
	ID           string   `json:"id"`
	HostName     string   `json:"host_name"`
	DNSName      string   `json:"dns_name"`
	OS           string   `json:"os"`
	UserLogin    string   `json:"user_login"`
	TailscaleIPs []string `json:"tailscale_ips"`
	Tags         []string `json:"tags"`
	Online       bool     `json:"online"`
	Active       bool     `json:"active"`
	CurAddr      string   `json:"cur_addr"`
	Relay        string   `json:"relay"`
	PeerRelay    string   `json:"peer_relay"`
}

type statusDTO struct {
	BackendState   string          `json:"backend_state"`
	AuthURL        string          `json:"auth_url"`
	MagicDNSSuffix string          `json:"magic_dns_suffix"`
	TailscaleIPs   []string        `json:"tailscale_ips"`
	Self           *statusPeerDTO  `json:"self"`
	Peers          []statusPeerDTO `json:"peers"`
	Health         []string        `json:"health"`
}

type pingDTO struct {
	IP             string  `json:"ip"`
	NodeIP         string  `json:"node_ip"`
	NodeName       string  `json:"node_name"`
	LatencyMs      float64 `json:"latency_ms"`
	Endpoint       string  `json:"endpoint"`
	PeerRelay      string  `json:"peer_relay"`
	DERPRegionID   int     `json:"derp_region_id"`
	DERPRegionCode string  `json:"derp_region_code"`
	IsDirect       bool    `json:"is_direct"`
}

type whoisDTO struct {
	NodeID       string   `json:"node_id"`
	HostName     string   `json:"host_name"`
	DNSName      string   `json:"dns_name"`
	LoginName    string   `json:"login_name"`
	DisplayName  string   `json:"display_name"`
	Tags         []string `json:"tags"`
	IP           string   `json:"ip"`
	TailscaleIPs []string `json:"tailscale_ips"`
}

func allocHandle() int64 {
	return nextHandle.Add(1)
}

func getServer(handle int64) (*serverEntry, error) {
	if handle <= 0 {
		return nil, fmt.Errorf("invalid tsnet server handle: %d", handle)
	}
	tableMu.RLock()
	entry, ok := servers[handle]
	tableMu.RUnlock()
	if !ok {
		return nil, fmt.Errorf("unknown or closed tsnet server handle: %d", handle)
	}
	return entry, nil
}

func newServer(hostname, stateDir, authKey, controlURL string, ephemeral bool) (int64, error) {
	hostname = strings.TrimSpace(hostname)
	if hostname == "" {
		return 0, errors.New("hostname must not be empty")
	}
	stateDir = strings.TrimSpace(stateDir)
	if stateDir != "" {
		if err := os.MkdirAll(stateDir, 0o700); err != nil {
			return 0, fmt.Errorf("create state_dir %q: %w", stateDir, err)
		}
		fi, err := os.Stat(stateDir)
		if err != nil {
			return 0, fmt.Errorf("stat state_dir %q: %w", stateDir, err)
		}
		if !fi.IsDir() {
			return 0, fmt.Errorf("state_dir %q is not a directory", stateDir)
		}
	}

	userLogf := func(string, ...any) {}
	if os.Getenv("TAILCABLE_TSNET_LOG") == "1" {
		userLogf = log.Printf
	}

	srv := &tsnet.Server{
		Hostname:   hostname,
		Dir:        stateDir,
		AuthKey:    authKey,
		ControlURL: strings.TrimSpace(controlURL),
		Ephemeral:  ephemeral,
		UserLogf:   userLogf,
	}

	ctx, cancel := context.WithCancel(context.Background())
	handle := allocHandle()
	hasAuth := authKey != "" || os.Getenv("TS_AUTHKEY") != "" || os.Getenv("TS_AUTH_KEY") != ""

	entry := &serverEntry{
		handle:    handle,
		hostname:  hostname,
		hasAuth:   hasAuth,
		srv:       srv,
		ctx:       ctx,
		cancel:    cancel,
		listeners: make(map[int64]struct{}),
	}

	tableMu.Lock()
	servers[handle] = entry
	tableMu.Unlock()

	return handle, nil
}

func (e *serverEntry) ensureStarted() (*local.Client, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.closed {
		return nil, errors.New("tsnet server is closed")
	}
	if !e.started {
		if err := e.srv.Start(); err != nil {
			return nil, fmt.Errorf("tsnet start: %w", err)
		}
		e.started = true
	}
	lc, err := e.srv.LocalClient()
	if err != nil {
		return nil, fmt.Errorf("tsnet local client: %w", err)
	}
	return lc, nil
}

func (e *serverEntry) isStarted() bool {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.started && !e.closed
}

func upServer(handle int64, timeoutMs int64) (code int32, authURL string, err error) {
	entry, err := getServer(handle)
	if err != nil {
		return tcStatusErr, "", err
	}

	lc, err := entry.ensureStarted()
	if err != nil {
		return tcStatusErr, "", err
	}

	timeout := defaultUpTimeout
	if timeoutMs > 0 {
		timeout = time.Duration(timeoutMs) * time.Millisecond
	}
	ctx, cancel := context.WithTimeout(entry.ctx, timeout)
	defer cancel()

	// Fast path: already running with Tailscale IP(s).
	if st, stErr := lc.StatusWithoutPeers(ctx); stErr == nil {
		if st.BackendState == ipn.Running.String() && len(st.TailscaleIPs) > 0 {
			return tcStatusOK, "", nil
		}
		if !entry.hasAuth && st.AuthURL != "" && st.BackendState == ipn.NeedsLogin.String() {
			return tcStatusNeedsLogin, st.AuthURL, nil
		}
	}

	watcher, err := lc.WatchIPNBus(ctx, ipn.NotifyInitialState)
	if err != nil {
		return tcStatusErr, "", fmt.Errorf("watch IPN bus: %w", err)
	}
	defer watcher.Close()

	// Ensure watcher unblocks immediately if ctx is cancelled/timed out.
	stopClose := context.AfterFunc(ctx, func() {
		_ = watcher.Close()
	})
	defer stopClose()

	var lastState ipn.State
	var lastAuthURL string

	for {
		n, nextErr := watcher.Next()
		if nextErr != nil {
			// Before returning timeout error, check if we already captured an AuthURL.
			if lastAuthURL != "" {
				return tcStatusNeedsLogin, lastAuthURL, nil
			}
			if checkCtx, checkCancel := context.WithTimeout(entry.ctx, 500*time.Millisecond); checkCtx.Err() == nil {
				st, stErr := lc.StatusWithoutPeers(checkCtx)
				checkCancel()
				if stErr == nil && st.AuthURL != "" {
					return tcStatusNeedsLogin, st.AuthURL, nil
				}
			} else {
				checkCancel()
			}
			if lastState == ipn.NeedsMachineAuth {
				return tcStatusErr, "", errors.New("tsnet up timed out: node requires admin approval (NeedsMachineAuth)")
			}
			return tcStatusErr, "", fmt.Errorf("tsnet up failed (last state %v): %w", lastState, nextErr)
		}

		if n.ErrMessage != nil && *n.ErrMessage != "" {
			return tcStatusErr, "", fmt.Errorf("tsnet backend error: %s", *n.ErrMessage)
		}
		if n.BrowseToURL != nil && *n.BrowseToURL != "" {
			lastAuthURL = *n.BrowseToURL
			if !entry.hasAuth {
				return tcStatusNeedsLogin, lastAuthURL, nil
			}
		}
		if n.State != nil {
			lastState = *n.State
			switch lastState {
			case ipn.Running:
				st, stErr := lc.StatusWithoutPeers(ctx)
				if stErr != nil {
					return tcStatusErr, "", fmt.Errorf("fetch running status: %w", stErr)
				}
				if len(st.TailscaleIPs) > 0 {
					return tcStatusOK, "", nil
				}
			case ipn.NeedsLogin:
				st, stErr := lc.StatusWithoutPeers(ctx)
				if stErr == nil && st.AuthURL != "" {
					lastAuthURL = st.AuthURL
					if !entry.hasAuth {
						return tcStatusNeedsLogin, lastAuthURL, nil
					}
				}
			}
		}
	}
}

func peerStatusToDTO(ps *ipnstate.PeerStatus, users map[tailcfg.UserID]tailcfg.UserProfile) statusPeerDTO {
	ips := make([]string, 0, len(ps.TailscaleIPs))
	for _, ip := range ps.TailscaleIPs {
		ips = append(ips, ip.String())
	}
	tags := []string{}
	if ps.Tags != nil && ps.Tags.Len() > 0 {
		tags = make([]string, 0, ps.Tags.Len())
		for i := 0; i < ps.Tags.Len(); i++ {
			tags = append(tags, ps.Tags.At(i))
		}
	}
	userLogin := ""
	if users != nil {
		if up, ok := users[ps.UserID]; ok {
			userLogin = up.LoginName
		}
	}
	return statusPeerDTO{
		ID:           string(ps.ID),
		HostName:     ps.HostName,
		DNSName:      strings.TrimSuffix(ps.DNSName, "."),
		OS:           ps.OS,
		UserLogin:    userLogin,
		TailscaleIPs: ips,
		Tags:         tags,
		Online:       ps.Online,
		Active:       ps.Active,
		CurAddr:      ps.CurAddr,
		Relay:        ps.Relay,
		PeerRelay:    ps.PeerRelay,
	}
}

func buildStatusDTO(st *ipnstate.Status) statusDTO {
	ips := make([]string, 0, len(st.TailscaleIPs))
	for _, ip := range st.TailscaleIPs {
		ips = append(ips, ip.String())
	}
	suffix := st.MagicDNSSuffix
	if st.CurrentTailnet != nil && st.CurrentTailnet.MagicDNSSuffix != "" {
		suffix = st.CurrentTailnet.MagicDNSSuffix
	}
	var selfDTO *statusPeerDTO
	if st.Self != nil {
		d := peerStatusToDTO(st.Self, st.User)
		selfDTO = &d
	}

	rawPeers := make([]*ipnstate.PeerStatus, 0, len(st.Peer))
	for _, ps := range st.Peer {
		if ps != nil {
			rawPeers = append(rawPeers, ps)
		}
	}
	ipnstate.SortPeers(rawPeers)

	peers := make([]statusPeerDTO, 0, len(rawPeers))
	for _, ps := range rawPeers {
		peers = append(peers, peerStatusToDTO(ps, st.User))
	}

	health := st.Health
	if health == nil {
		health = []string{}
	}

	return statusDTO{
		BackendState:   st.BackendState,
		AuthURL:        st.AuthURL,
		MagicDNSSuffix: suffix,
		TailscaleIPs:   ips,
		Self:           selfDTO,
		Peers:          peers,
		Health:         health,
	}
}

func statusJSON(handle int64) (string, error) {
	entry, err := getServer(handle)
	if err != nil {
		return "", err
	}

	if !entry.isStarted() {
		dto := statusDTO{
			BackendState: "NoState",
			TailscaleIPs: []string{},
			Peers:        []statusPeerDTO{},
			Health:       []string{},
		}
		b, mErr := json.Marshal(dto)
		if mErr != nil {
			return "", mErr
		}
		return string(b), nil
	}

	lc, err := entry.ensureStarted()
	if err != nil {
		return "", err
	}

	ctx, cancel := context.WithTimeout(entry.ctx, defaultLocalAPITimeout)
	defer cancel()

	st, err := lc.Status(ctx)
	if err != nil {
		return "", fmt.Errorf("tsnet status: %w", err)
	}
	dto := buildStatusDTO(st)
	b, err := json.Marshal(dto)
	if err != nil {
		return "", fmt.Errorf("marshal status: %w", err)
	}
	return string(b), nil
}

func buildPingDTO(res *ipnstate.PingResult) pingDTO {
	isDirect := res.Endpoint != "" && res.DERPRegionID == 0 && res.PeerRelay == ""
	return pingDTO{
		IP:             res.IP,
		NodeIP:         res.NodeIP,
		NodeName:       res.NodeName,
		LatencyMs:      res.LatencySeconds * 1000.0,
		Endpoint:       res.Endpoint,
		PeerRelay:      res.PeerRelay,
		DERPRegionID:   res.DERPRegionID,
		DERPRegionCode: res.DERPRegionCode,
		IsDirect:       isDirect,
	}
}

func pingJSON(handle int64, ipStr string) (string, error) {
	entry, err := getServer(handle)
	if err != nil {
		return "", err
	}
	if !entry.isStarted() {
		return "", errors.New("tsnet server is not started")
	}
	ip, err := netip.ParseAddr(strings.TrimSpace(ipStr))
	if err != nil {
		return "", fmt.Errorf("invalid ping IP %q: %w", ipStr, err)
	}

	lc, err := entry.ensureStarted()
	if err != nil {
		return "", err
	}

	ctx, cancel := context.WithTimeout(entry.ctx, defaultLocalAPITimeout)
	defer cancel()

	res, err := lc.Ping(ctx, ip, tailcfg.PingDisco)
	if err != nil {
		return "", fmt.Errorf("tsnet ping %s: %w", ip, err)
	}
	if res.Err != "" {
		return "", fmt.Errorf("tsnet ping %s: %s", ip, res.Err)
	}

	b, err := json.Marshal(buildPingDTO(res))
	if err != nil {
		return "", fmt.Errorf("marshal ping result: %w", err)
	}
	return string(b), nil
}

func buildWhoIsDTO(who *apitype.WhoIsResponse, fallbackRemoteAddr string) whoisDTO {
	dto := whoisDTO{
		Tags:         []string{},
		TailscaleIPs: []string{},
	}
	if who == nil {
		return dto
	}
	if who.Node != nil {
		if who.Node.StableID != "" {
			dto.NodeID = string(who.Node.StableID)
		} else {
			dto.NodeID = strconv.FormatInt(int64(who.Node.ID), 10)
		}
		dto.DNSName = strings.TrimSuffix(who.Node.Name, ".")
		if who.Node.Hostinfo.Valid() && who.Node.Hostinfo.Hostname() != "" {
			dto.HostName = who.Node.Hostinfo.Hostname()
		} else if who.Node.ComputedName != "" {
			dto.HostName = who.Node.ComputedName
		} else {
			dto.HostName = dto.DNSName
		}
		if len(who.Node.Tags) > 0 {
			dto.Tags = append([]string(nil), who.Node.Tags...)
		}
		for _, pfx := range who.Node.Addresses {
			addr := pfx.Addr()
			if !addr.IsValid() {
				continue
			}
			dto.TailscaleIPs = append(dto.TailscaleIPs, addr.String())
			if dto.IP == "" || (addr.Is4() && !strings.Contains(dto.IP, ".")) {
				dto.IP = addr.String()
			}
		}
	}
	if dto.IP == "" {
		if ap, err := netip.ParseAddrPort(fallbackRemoteAddr); err == nil {
			dto.IP = ap.Addr().String()
		} else if ip, err := netip.ParseAddr(fallbackRemoteAddr); err == nil {
			dto.IP = ip.String()
		}
	}
	if who.UserProfile != nil {
		dto.LoginName = who.UserProfile.LoginName
		dto.DisplayName = who.UserProfile.DisplayName
	}
	return dto
}

func whoisJSON(handle int64, remoteAddr string) (string, error) {
	entry, err := getServer(handle)
	if err != nil {
		return "", err
	}
	if !entry.isStarted() {
		return "", errors.New("tsnet server is not started")
	}
	remoteAddr = strings.TrimSpace(remoteAddr)
	if remoteAddr == "" {
		return "", errors.New("remote_addr must not be empty")
	}

	lc, err := entry.ensureStarted()
	if err != nil {
		return "", err
	}

	ctx, cancel := context.WithTimeout(entry.ctx, defaultWhoIsTimeout)
	defer cancel()

	who, err := lc.WhoIs(ctx, remoteAddr)
	if err != nil {
		return "", fmt.Errorf("tsnet whois %q: %w", remoteAddr, err)
	}
	b, err := json.Marshal(buildWhoIsDTO(who, remoteAddr))
	if err != nil {
		return "", fmt.Errorf("marshal whois: %w", err)
	}
	return string(b), nil
}

func validateLoopbackAddr(addr string) (string, error) {
	ap, err := netip.ParseAddrPort(strings.TrimSpace(addr))
	if err != nil {
		return "", fmt.Errorf("invalid target_local_addr %q: %w", addr, err)
	}
	if !ap.Addr().IsLoopback() {
		return "", fmt.Errorf("target_local_addr %q must be a loopback address", addr)
	}
	if ap.Port() == 0 {
		return "", fmt.Errorf("target_local_addr %q must have non-zero port", addr)
	}
	return ap.String(), nil
}

func decodeSecretHex(secretHex string) ([bridgeSecretLen]byte, error) {
	var out [bridgeSecretLen]byte
	raw, err := hex.DecodeString(strings.TrimSpace(secretHex))
	if err != nil {
		return out, fmt.Errorf("invalid secret hex: %w", err)
	}
	if len(raw) != bridgeSecretLen {
		return out, fmt.Errorf("secret must be %d bytes (%d hex chars), got %d bytes", bridgeSecretLen, bridgeSecretLen*2, len(raw))
	}
	copy(out[:], raw)
	return out, nil
}

func tuneLoopbackTCP(conn net.Conn) {
	if tc, ok := conn.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
		_ = tc.SetReadBuffer(bridgeSocketBufBytes)
		_ = tc.SetWriteBuffer(bridgeSocketBufBytes)
	}
}

func writeFull(w io.Writer, buf []byte) error {
	for len(buf) > 0 {
		n, err := w.Write(buf)
		if err != nil {
			return err
		}
		buf = buf[n:]
	}
	return nil
}

type closeWriter interface {
	CloseWrite() error
}

// bridgeBidirectional relays raw bytes between a and b with zero head-of-line
// blocking, half-close propagation on clean EOF, and immediate teardown on
// error or context cancellation.
func bridgeBidirectional(ctx context.Context, a, b net.Conn) {
	stopCancel := context.AfterFunc(ctx, func() {
		_ = a.Close()
		_ = b.Close()
	})
	defer stopCancel()

	var wg sync.WaitGroup
	wg.Add(2)

	copyHalf := func(dst, src net.Conn) {
		defer wg.Done()
		bufPtr := copyBufPool.Get().(*[]byte)
		defer copyBufPool.Put(bufPtr)

		_, err := io.CopyBuffer(dst, src, *bufPtr)
		if err != nil {
			_ = dst.Close()
			_ = src.Close()
			return
		}
		if cw, ok := dst.(closeWriter); ok {
			_ = cw.CloseWrite()
		} else {
			_ = dst.Close()
		}
	}

	go copyHalf(a, b)
	go copyHalf(b, a)
	wg.Wait()

	_ = a.Close()
	_ = b.Close()
}

// forwardAcceptedToLoopback dials the Rust-owned loopback listener, writes the
// authenticated prelude [32-byte secret][u16 BE remote_addr_len][remote_addr],
// and bridges raw stream bytes bidirectionally.
func forwardAcceptedToLoopback(ctx context.Context, tsConn net.Conn, targetLocalAddr string, secret [bridgeSecretLen]byte) {
	remoteAddr := ""
	if ra := tsConn.RemoteAddr(); ra != nil {
		remoteAddr = ra.String()
	}
	if len(remoteAddr) == 0 || len(remoteAddr) > bridgeMaxAddrLen {
		_ = tsConn.Close()
		return
	}

	dialer := &net.Dialer{Timeout: defaultLoopbackDialWait}
	localConn, err := dialer.DialContext(ctx, "tcp", targetLocalAddr)
	if err != nil {
		_ = tsConn.Close()
		return
	}
	tuneLoopbackTCP(localConn)

	header := make([]byte, bridgeSecretLen+2+len(remoteAddr))
	copy(header[:bridgeSecretLen], secret[:])
	binary.BigEndian.PutUint16(header[bridgeSecretLen:bridgeSecretLen+2], uint16(len(remoteAddr)))
	copy(header[bridgeSecretLen+2:], remoteAddr)

	_ = localConn.SetWriteDeadline(time.Now().Add(defaultHandshakeTimeout))
	if err := writeFull(localConn, header); err != nil {
		_ = localConn.Close()
		_ = tsConn.Close()
		return
	}
	_ = localConn.SetWriteDeadline(time.Time{})

	bridgeBidirectional(ctx, tsConn, localConn)
}

func runListenerAcceptLoop(lEntry *listenerEntry, targetLocalAddr string, secret [bridgeSecretLen]byte) {
	for {
		tsConn, err := lEntry.tsLn.Accept()
		if err != nil {
			return
		}
		go forwardAcceptedToLoopback(lEntry.ctx, tsConn, targetLocalAddr, secret)
	}
}

func listenBridge(handle int64, port uint16, targetLocalAddr string, secretHex string) (int64, uint16, error) {
	entry, err := getServer(handle)
	if err != nil {
		return 0, 0, err
	}
	validTarget, err := validateLoopbackAddr(targetLocalAddr)
	if err != nil {
		return 0, 0, err
	}
	secret, err := decodeSecretHex(secretHex)
	if err != nil {
		return 0, 0, err
	}

	if _, err := entry.ensureStarted(); err != nil {
		return 0, 0, err
	}

	tsLn, err := entry.srv.Listen("tcp", fmt.Sprintf(":%d", port))
	if err != nil {
		return 0, 0, fmt.Errorf("tsnet listen :%d: %w", port, err)
	}

	actualPort := port
	if _, portStr, splitErr := net.SplitHostPort(tsLn.Addr().String()); splitErr == nil {
		if parsed, pErr := strconv.ParseUint(portStr, 10, 16); pErr == nil {
			actualPort = uint16(parsed)
		}
	}

	lCtx, lCancel := context.WithCancel(entry.ctx)
	lHandle := allocHandle()
	lEntry := &listenerEntry{
		handle:       lHandle,
		serverHandle: handle,
		tsLn:         tsLn,
		ctx:          lCtx,
		cancel:       lCancel,
	}

	entry.mu.Lock()
	if entry.closed {
		entry.mu.Unlock()
		lCancel()
		_ = tsLn.Close()
		return 0, 0, errors.New("tsnet server is closed")
	}
	entry.listeners[lHandle] = struct{}{}
	entry.mu.Unlock()

	tableMu.Lock()
	listeners[lHandle] = lEntry
	tableMu.Unlock()

	go runListenerAcceptLoop(lEntry, validTarget, secret)

	return lHandle, actualPort, nil
}

// startOneShotDialBridge opens an ephemeral 127.0.0.1:0 listener guarded by a
// fresh 32-byte CSPRNG secret, validates the connecting local client in
// constant time, sends a 1-byte OK ack, and bridges raw bytes with remoteConn.
func startOneShotDialBridge(ctx context.Context, remoteConn net.Conn, acceptWindow time.Duration) (string, string, error) {
	var secret [bridgeSecretLen]byte
	if _, err := crand.Read(secret[:]); err != nil {
		_ = remoteConn.Close()
		return "", "", fmt.Errorf("generate loopback secret: %w", err)
	}

	localLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		_ = remoteConn.Close()
		return "", "", fmt.Errorf("listen local dial bridge: %w", err)
	}

	if acceptWindow <= 0 {
		acceptWindow = defaultBridgeAcceptWait
	}
	deadline := time.Now().Add(acceptWindow)
	if tcpLn, ok := localLn.(*net.TCPListener); ok {
		_ = tcpLn.SetDeadline(deadline)
	}

	go func() {
		stopCancel := context.AfterFunc(ctx, func() {
			_ = localLn.Close()
		})
		defer stopCancel()

		var authedConn net.Conn
		for {
			localConn, acceptErr := localLn.Accept()
			if acceptErr != nil {
				break
			}
			tuneLoopbackTCP(localConn)

			var got [bridgeSecretLen]byte
			hsDeadline := time.Now().Add(defaultHandshakeTimeout)
			if hsDeadline.After(deadline) {
				hsDeadline = deadline
			}
			_ = localConn.SetReadDeadline(hsDeadline)
			if _, rErr := io.ReadFull(localConn, got[:]); rErr != nil {
				_ = localConn.Close()
				continue
			}
			if subtle.ConstantTimeCompare(got[:], secret[:]) != 1 {
				// Reject unauthorized local client without aborting legitimate caller.
				_ = localConn.Close()
				continue
			}
			_ = localConn.SetReadDeadline(time.Time{})

			// Send 1-byte OK acknowledgement before raw bytes flow.
			_ = localConn.SetWriteDeadline(time.Now().Add(defaultHandshakeTimeout))
			if err := writeFull(localConn, []byte{bridgeDialAckByte}); err != nil {
				_ = localConn.Close()
				break
			}
			_ = localConn.SetWriteDeadline(time.Time{})

			authedConn = localConn
			break
		}

		// Always close the one-shot listener immediately.
		_ = localLn.Close()
		stopCancel()

		if authedConn == nil {
			_ = remoteConn.Close()
			return
		}

		bridgeBidirectional(ctx, remoteConn, authedConn)
	}()

	return localLn.Addr().String(), hex.EncodeToString(secret[:]), nil
}

func dialBridge(handle int64, peerAddr string, port uint16, timeoutMs int64) (string, string, error) {
	entry, err := getServer(handle)
	if err != nil {
		return "", "", err
	}
	peerAddr = strings.TrimSpace(peerAddr)
	if peerAddr == "" {
		return "", "", errors.New("peer_addr must not be empty")
	}
	if port == 0 {
		return "", "", errors.New("port must be non-zero")
	}

	if _, err := entry.ensureStarted(); err != nil {
		return "", "", err
	}

	timeout := defaultDialTimeout
	if timeoutMs > 0 {
		timeout = time.Duration(timeoutMs) * time.Millisecond
	}
	dialCtx, dialCancel := context.WithTimeout(entry.ctx, timeout)
	defer dialCancel()

	target := net.JoinHostPort(peerAddr, strconv.Itoa(int(port)))
	tsConn, err := entry.srv.Dial(dialCtx, "tcp", target)
	if err != nil {
		return "", "", fmt.Errorf("tsnet dial %s: %w", target, err)
	}

	return startOneShotDialBridge(entry.ctx, tsConn, defaultBridgeAcceptWait)
}

func closeListenerHandle(listenerHandle int64) error {
	if listenerHandle <= 0 {
		return fmt.Errorf("invalid listener handle: %d", listenerHandle)
	}

	tableMu.Lock()
	lEntry, ok := listeners[listenerHandle]
	var sEntry *serverEntry
	if ok {
		delete(listeners, listenerHandle)
		sEntry = servers[lEntry.serverHandle]
	}
	tableMu.Unlock()

	if !ok {
		return fmt.Errorf("unknown or already closed listener handle: %d", listenerHandle)
	}

	if sEntry != nil {
		sEntry.mu.Lock()
		delete(sEntry.listeners, listenerHandle)
		sEntry.mu.Unlock()
	}

	lEntry.closeOnce.Do(func() {
		lEntry.cancel()
		_ = lEntry.tsLn.Close()
	})
	return nil
}

func closeServerHandle(handle int64) error {
	if handle <= 0 {
		return fmt.Errorf("invalid tsnet server handle: %d", handle)
	}

	tableMu.Lock()
	entry, ok := servers[handle]
	if ok {
		delete(servers, handle)
	}
	tableMu.Unlock()

	if !ok {
		return fmt.Errorf("unknown or already closed tsnet server handle: %d", handle)
	}

	// Unblock any in-flight Up/Dial/Status/Ping/WhoIs/bridge calls immediately.
	entry.cancel()

	// Serialize against ensureStarted so tsnet.Server.Close is never called
	// before or concurrently with tsnet.Server.Start.
	entry.mu.Lock()
	entry.closed = true
	shouldCloseSrv := entry.started
	ownedListeners := make([]int64, 0, len(entry.listeners))
	for lh := range entry.listeners {
		ownedListeners = append(ownedListeners, lh)
	}
	clear(entry.listeners)
	entry.mu.Unlock()

	for _, lh := range ownedListeners {
		_ = closeListenerHandle(lh)
	}

	if shouldCloseSrv {
		if err := entry.srv.Close(); err != nil && !errors.Is(err, net.ErrClosed) {
			return err
		}
	}
	return nil
}
