package com.offlineprotocol.sdk;


public enum FfiConverterTypeLinkedDevice implements FfiConverterRustBuffer<LinkedDevice> {
  INSTANCE;

  @Override
  public LinkedDevice read(java.nio.ByteBuffer buf) {
    return new LinkedDevice(
      FfiConverterString.INSTANCE.read(buf),
      FfiConverterOptionalString.INSTANCE.read(buf),
      FfiConverterOptionalLong.INSTANCE.read(buf),
      FfiConverterBoolean.INSTANCE.read(buf)
    );
  }

  @Override
  public long allocationSize(LinkedDevice value) {
      return (
            FfiConverterString.INSTANCE.allocationSize(value.address()) +
            FfiConverterOptionalString.INSTANCE.allocationSize(value.name()) +
            FfiConverterOptionalLong.INSTANCE.allocationSize(value.lastActiveMs()) +
            FfiConverterBoolean.INSTANCE.allocationSize(value.thisDevice())
      );
  }

  @Override
  public void write(LinkedDevice value, java.nio.ByteBuffer buf) {
      FfiConverterString.INSTANCE.write(value.address(), buf);
      FfiConverterOptionalString.INSTANCE.write(value.name(), buf);
      FfiConverterOptionalLong.INSTANCE.write(value.lastActiveMs(), buf);
      FfiConverterBoolean.INSTANCE.write(value.thisDevice(), buf);
  }
}
