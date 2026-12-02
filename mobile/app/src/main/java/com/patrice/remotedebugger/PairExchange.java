package com.patrice.remotedebugger;

import org.bouncycastle.crypto.agreement.jpake.JPAKEParticipant;
import org.bouncycastle.crypto.agreement.jpake.JPAKERound1Payload;
import org.bouncycastle.crypto.agreement.jpake.JPAKERound2Payload;
import org.bouncycastle.crypto.agreement.jpake.JPAKERound3Payload;
import org.json.JSONArray;
import org.json.JSONObject;

import java.io.IOException;
import java.math.BigInteger;
import java.security.MessageDigest;
import java.util.Arrays;
import java.util.UUID;

final class PairExchange implements AutoCloseable {
    static final String PROTOCOL = "RemoteDebugger.Pair.JPAKE.v2";
    private final JPAKEParticipant participant;
    private final String fingerprint, binary, peerRole;
    private String peer;
    private BigInteger material;
    private byte[] key;

    PairExchange(String secret, String fingerprint, String binary) {
        this("controller", secret, fingerprint, binary);
    }

    PairExchange(String role, String secret, String fingerprint, String binary) {
        if (!secret.matches("[0-9]{6}") && !Wire.hashValue(secret)) throw new IllegalArgumentException("Invalid pairing code.");
        this.fingerprint = fingerprint;
        this.binary = binary;
        peerRole = "controller".equals(role) ? "agent" : "controller";
        char[] password = secret.toCharArray();
        try { participant = new JPAKEParticipant(role + "-" + UUID.randomUUID().toString().replace("-", ""), password); }
        finally { Arrays.fill(password, '\0'); }
    }

    JSONObject round1() {
        var r = participant.createRound1PayloadToSend();
        BigInteger[] x1 = r.getKnowledgeProofForX1(), x2 = r.getKnowledgeProofForX2();
        return frame(r.getParticipantId(), r.getGx1(), r.getGx2(), x1[0], x1[1], x2[0], x2[1]);
    }

    void accept1(JSONObject frame) throws Exception {
        BigInteger[] n = decode(frame, 6);
        participant.validateRound1PayloadReceived(new JPAKERound1Payload(peer, n[0], n[1],
                new BigInteger[]{n[2], n[3]}, new BigInteger[]{n[4], n[5]}));
    }

    JSONObject round2() {
        var r = participant.createRound2PayloadToSend();
        BigInteger[] p = r.getKnowledgeProofForX2s();
        return frame(r.getParticipantId(), r.getA(), p[0], p[1]);
    }

    void accept2(JSONObject frame) throws Exception {
        BigInteger[] n = decode(frame, 3);
        participant.validateRound2PayloadReceived(new JPAKERound2Payload(peer, n[0], new BigInteger[]{n[1], n[2]}));
    }

    JSONObject round3() {
        material = participant.calculateKeyingMaterial();
        var r = participant.createRound3PayloadToSend(material);
        return frame(r.getParticipantId(), r.getMacTag());
    }

    void accept3(JSONObject frame) throws Exception {
        BigInteger[] n = decode(frame, 1);
        participant.validateRound3PayloadReceived(new JPAKERound3Payload(peer, n[0]), material);
        byte[] raw = material.toByteArray();
        material = null;
        byte[] unsigned = raw[0] == 0 ? Arrays.copyOfRange(raw, 1, raw.length) : raw;
        byte[] prk = Wire.hmac(new byte[32], unsigned);
        try { key = Wire.hmac(prk, Wire.utf8(PROTOCOL + "|" + fingerprint + "|" + binary + "\u0001")); }
        finally {
            Arrays.fill(prk, (byte) 0);
            Arrays.fill(raw, (byte) 0);
            Arrays.fill(unsigned, (byte) 0);
        }
    }

    String proof(String sender, String token) throws Exception {
        if (key == null) throw new IOException("Pairing is incomplete.");
        return Wire.hex(Wire.hmac(key, Wire.utf8(PROTOCOL + "|" + sender + "|" + fingerprint + "|" + binary + "|" + token)));
    }

    boolean verifies(String proof, String token) throws Exception {
        return Wire.hashValue(token) && verifies(proof, "agent", token);
    }

    boolean verifies(String proof, String role, String token) throws Exception {
        return Wire.hashValue(proof) && MessageDigest.isEqual(Wire.utf8(proof(role, token)), Wire.utf8(proof));
    }

    private BigInteger[] decode(JSONObject frame, int count) throws Exception {
        String identity = frame.getString("participantId");
        var values = frame.getJSONArray("values");
        if (!identity.matches(peerRole + "-[a-fA-F0-9]{32}") || (peer != null && !peer.equals(identity)) || values.length() != count)
            throw new IOException("The pairing identity changed.");
        peer = identity;
        BigInteger[] decoded = new BigInteger[count];
        for (int i = 0; i < count; i++) {
            String value = values.getString(i);
            if (value.length() > 800 || !value.matches("-?[a-fA-F0-9]+")) throw new IOException("Invalid pairing response.");
            decoded[i] = new BigInteger(value, 16);
        }
        return decoded;
    }

    private static JSONObject frame(String id, BigInteger... values) {
        var encoded = new JSONArray();
        for (BigInteger value : values) encoded.put(value.toString(16));
        return Wire.json("participantId", id, "values", encoded);
    }

    @Override public void close() {
        material = null;
        if (key != null) Arrays.fill(key, (byte) 0);
    }
}
