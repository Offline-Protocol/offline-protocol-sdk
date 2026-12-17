package com.offlineprotocol.sdk;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * A thread-safe in-memory store, as a host writes one, behind both storage
 * interfaces, which have the same methods.
 */
final class MemoryStorage implements MlsStorageProvider, ProtocolStateStorageProvider {
    private final Map<String, byte[]> entries = new ConcurrentHashMap<>();

    private static String key(String type, String id) {
        return type + '\u0000' + id;
    }

    int size() {
        return entries.size();
    }

    @Override
    public void store(String keyType, String keyId, byte[] data) {
        entries.put(key(keyType, keyId), data.clone());
    }

    @Override
    public byte[] load(String keyType, String keyId) {
        byte[] v = entries.get(key(keyType, keyId));
        return v == null ? null : v.clone();
    }

    @Override
    public void delete(String keyType, String keyId) {
        entries.remove(key(keyType, keyId));
    }

    @Override
    public List<String> listKeys(String keyType) {
        List<String> ids = new ArrayList<>();
        String prefix = keyType + '\u0000';
        for (String k : entries.keySet()) {
            if (k.startsWith(prefix)) {
                ids.add(k.substring(prefix.length()));
            }
        }
        return ids;
    }
}
