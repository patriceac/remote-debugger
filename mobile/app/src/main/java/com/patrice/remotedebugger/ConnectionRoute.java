package com.patrice.remotedebugger;

import java.net.InetAddress;

enum ConnectionRoute {
    LAN, WAN, RELAY;

    static ConnectionRoute direct(InetAddress remote) {
        byte[] address = remote.getAddress();
        return remote.isSiteLocalAddress() || remote.isLinkLocalAddress() || remote.isLoopbackAddress() ||
                (address.length == 16 && (address[0] & 0xfe) == 0xfc) ? LAN : WAN;
    }
}
