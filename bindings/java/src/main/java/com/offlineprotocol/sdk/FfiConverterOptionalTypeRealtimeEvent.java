package com.offlineprotocol.sdk;

public enum FfiConverterOptionalTypeRealtimeEvent implements FfiConverterRustBuffer<RealtimeEvent> {
  INSTANCE;

  @Override
  public RealtimeEvent read(java.nio.ByteBuffer buf) {
    if (buf.get() == (byte)0) {
      return null;
    }
    return FfiConverterTypeRealtimeEvent.INSTANCE.read(buf);
  }

  @Override
  public long allocationSize(RealtimeEvent value) {
    if (value == null) {
      return 1L;
    } else {
      return 1L + FfiConverterTypeRealtimeEvent.INSTANCE.allocationSize(value);
    }
  }

  @Override
  public void write(RealtimeEvent value, java.nio.ByteBuffer buf) {
    if (value == null) {
      buf.put((byte)0);
    } else {
      buf.put((byte)1);
      FfiConverterTypeRealtimeEvent.INSTANCE.write(value, buf);
    }
  }
}
