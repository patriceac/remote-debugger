package com.patrice.remotedebugger;

import org.junit.Test;

import java.net.InetSocketAddress;

import static org.junit.Assert.*;

public class DiscoveryChallengesTest {
    @Test public void repliesMatchEitherBroadcastOnceAndOnlyFromTheChallengingPc() {
        var pc = new InetSocketAddress("192.0.2.1", 45833);
        String a = "A".repeat(64), b = "B".repeat(64), other = "C".repeat(64);
        for (String reply : new String[]{a, b}) {
            var scan = new SupportClient.DiscoveryChallenges(2);
            assertFalse(scan.shouldSign(pc, "invalid"));
            assertTrue(scan.shouldSign(pc, a));
            assertFalse(scan.shouldSign(pc, a));
            assertTrue(scan.shouldSign(pc, b));
            assertFalse(scan.shouldSign(pc, other));
            assertFalse(scan.accept(new InetSocketAddress("192.0.2.2", 45833), reply));
            assertFalse(scan.accept(pc, other));
            assertTrue(scan.accept(pc, reply));
            assertFalse(scan.accept(pc, reply));
            assertFalse(scan.shouldSign(pc, a));
        }
    }
}
