package main

/*
#include <stdint.h>
#include <stdlib.h>
*/
import "C"
import "unsafe"

func clearOutStr(out **C.char) {
	if out != nil {
		*out = nil
	}
}

func setOutStr(out **C.char, s string) {
	if out != nil {
		*out = C.CString(s)
	}
}

func cGoStr(ptr *C.char) string {
	if ptr == nil {
		return ""
	}
	return C.GoString(ptr)
}

//export tc_tsnet_new
func tc_tsnet_new(
	hostname *C.char,
	stateDir *C.char,
	authKey *C.char,
	controlURL *C.char,
	ephemeral C.int32_t,
	errOut **C.char,
) C.int64_t {
	clearOutStr(errOut)
	h, err := newServer(
		cGoStr(hostname),
		cGoStr(stateDir),
		cGoStr(authKey),
		cGoStr(controlURL),
		ephemeral != 0,
	)
	if err != nil {
		setOutStr(errOut, err.Error())
		return 0
	}
	return C.int64_t(h)
}

//export tc_tsnet_up
func tc_tsnet_up(
	handle C.int64_t,
	timeoutMs C.int64_t,
	authURLOut **C.char,
	errOut **C.char,
) C.int32_t {
	clearOutStr(authURLOut)
	clearOutStr(errOut)
	code, authURL, err := upServer(int64(handle), int64(timeoutMs))
	if authURL != "" {
		setOutStr(authURLOut, authURL)
	}
	if err != nil {
		setOutStr(errOut, err.Error())
	}
	return C.int32_t(code)
}

//export tc_tsnet_status_json
func tc_tsnet_status_json(
	handle C.int64_t,
	jsonOut **C.char,
	errOut **C.char,
) C.int32_t {
	clearOutStr(jsonOut)
	clearOutStr(errOut)
	out, err := statusJSON(int64(handle))
	if err != nil {
		setOutStr(errOut, err.Error())
		return C.int32_t(tcStatusErr)
	}
	setOutStr(jsonOut, out)
	return C.int32_t(tcStatusOK)
}

//export tc_tsnet_ping_json
func tc_tsnet_ping_json(
	handle C.int64_t,
	ipStr *C.char,
	jsonOut **C.char,
	errOut **C.char,
) C.int32_t {
	clearOutStr(jsonOut)
	clearOutStr(errOut)
	out, err := pingJSON(int64(handle), cGoStr(ipStr))
	if err != nil {
		setOutStr(errOut, err.Error())
		return C.int32_t(tcStatusErr)
	}
	setOutStr(jsonOut, out)
	return C.int32_t(tcStatusOK)
}

//export tc_tsnet_whois_json
func tc_tsnet_whois_json(
	handle C.int64_t,
	remoteAddr *C.char,
	jsonOut **C.char,
	errOut **C.char,
) C.int32_t {
	clearOutStr(jsonOut)
	clearOutStr(errOut)
	out, err := whoisJSON(int64(handle), cGoStr(remoteAddr))
	if err != nil {
		setOutStr(errOut, err.Error())
		return C.int32_t(tcStatusErr)
	}
	setOutStr(jsonOut, out)
	return C.int32_t(tcStatusOK)
}

//export tc_tsnet_listen_bridge
func tc_tsnet_listen_bridge(
	handle C.int64_t,
	port C.uint16_t,
	targetLocalAddr *C.char,
	secretHex *C.char,
	actualPortOut *C.uint16_t,
	errOut **C.char,
) C.int64_t {
	clearOutStr(errOut)
	if actualPortOut != nil {
		*actualPortOut = 0
	}
	lh, actualPort, err := listenBridge(
		int64(handle),
		uint16(port),
		cGoStr(targetLocalAddr),
		cGoStr(secretHex),
	)
	if err != nil {
		setOutStr(errOut, err.Error())
		return 0
	}
	if actualPortOut != nil {
		*actualPortOut = C.uint16_t(actualPort)
	}
	return C.int64_t(lh)
}

//export tc_tsnet_dial_bridge
func tc_tsnet_dial_bridge(
	handle C.int64_t,
	peerAddr *C.char,
	port C.uint16_t,
	timeoutMs C.int64_t,
	localAddrOut **C.char,
	secretHexOut **C.char,
	errOut **C.char,
) C.int32_t {
	clearOutStr(localAddrOut)
	clearOutStr(secretHexOut)
	clearOutStr(errOut)

	localAddr, secretHex, err := dialBridge(
		int64(handle),
		cGoStr(peerAddr),
		uint16(port),
		int64(timeoutMs),
	)
	if err != nil {
		setOutStr(errOut, err.Error())
		return C.int32_t(tcStatusErr)
	}
	setOutStr(localAddrOut, localAddr)
	setOutStr(secretHexOut, secretHex)
	return C.int32_t(tcStatusOK)
}

//export tc_tsnet_listener_close
func tc_tsnet_listener_close(
	listenerHandle C.int64_t,
	errOut **C.char,
) C.int32_t {
	clearOutStr(errOut)
	if err := closeListenerHandle(int64(listenerHandle)); err != nil {
		setOutStr(errOut, err.Error())
		return C.int32_t(tcStatusErr)
	}
	return C.int32_t(tcStatusOK)
}

//export tc_tsnet_close
func tc_tsnet_close(
	handle C.int64_t,
	errOut **C.char,
) C.int32_t {
	clearOutStr(errOut)
	if err := closeServerHandle(int64(handle)); err != nil {
		setOutStr(errOut, err.Error())
		return C.int32_t(tcStatusErr)
	}
	return C.int32_t(tcStatusOK)
}

//export tc_free_str
func tc_free_str(ptr *C.char) {
	if ptr != nil {
		C.free(unsafe.Pointer(ptr))
	}
}

func main() {}
