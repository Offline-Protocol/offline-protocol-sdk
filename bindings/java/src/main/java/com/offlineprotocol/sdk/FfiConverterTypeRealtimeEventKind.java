package com.offlineprotocol.sdk;


public enum FfiConverterTypeRealtimeEventKind implements FfiConverterRustBuffer<RealtimeEventKind> {
    INSTANCE;

    @Override
    public RealtimeEventKind read(java.nio.ByteBuffer buf) {
        try {
            return RealtimeEventKind.values()[buf.getInt() - 1];
        } catch (java.lang.IndexOutOfBoundsException e) {
            throw new java.lang.RuntimeException("invalid enum value, something is very wrong!!", e);
        }
    }

    @Override
    public long allocationSize(RealtimeEventKind value) {
        return 4L;
    }

    @Override
    public void write(RealtimeEventKind value, java.nio.ByteBuffer buf) {
        buf.putInt(value.ordinal() + 1);
    }
}


