package com.offlineprotocol.sdk;


public enum FfiConverterTypeRealtimeEvent implements FfiConverterRustBuffer<RealtimeEvent> {
  INSTANCE;

  @Override
  public RealtimeEvent read(java.nio.ByteBuffer buf) {
    return new RealtimeEvent(
      FfiConverterTypeRealtimeEventKind.INSTANCE.read(buf),
      FfiConverterOptionalByte.INSTANCE.read(buf),
      FfiConverterOptionalSequenceByte.INSTANCE.read(buf),
      FfiConverterOptionalString.INSTANCE.read(buf)
    );
  }

  @Override
  public long allocationSize(RealtimeEvent value) {
      return (
            FfiConverterTypeRealtimeEventKind.INSTANCE.allocationSize(value.kind()) +
            FfiConverterOptionalByte.INSTANCE.allocationSize(value.key()) +
            FfiConverterOptionalSequenceByte.INSTANCE.allocationSize(value.data()) +
            FfiConverterOptionalString.INSTANCE.allocationSize(value.reason())
      );
  }

  @Override
  public void write(RealtimeEvent value, java.nio.ByteBuffer buf) {
      FfiConverterTypeRealtimeEventKind.INSTANCE.write(value.kind(), buf);
      FfiConverterOptionalByte.INSTANCE.write(value.key(), buf);
      FfiConverterOptionalSequenceByte.INSTANCE.write(value.data(), buf);
      FfiConverterOptionalString.INSTANCE.write(value.reason(), buf);
  }
}
