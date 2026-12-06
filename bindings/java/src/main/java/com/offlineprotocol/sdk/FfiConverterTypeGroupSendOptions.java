package com.offlineprotocol.sdk;


public enum FfiConverterTypeGroupSendOptions implements FfiConverterRustBuffer<GroupSendOptions> {
  INSTANCE;

  @Override
  public GroupSendOptions read(java.nio.ByteBuffer buf) {
    return new GroupSendOptions(
      FfiConverterOptionalTypeMessagePriority.INSTANCE.read(buf),
      FfiConverterOptionalString.INSTANCE.read(buf),
      FfiConverterBoolean.INSTANCE.read(buf)
    );
  }

  @Override
  public long allocationSize(GroupSendOptions value) {
      return (
            FfiConverterOptionalTypeMessagePriority.INSTANCE.allocationSize(value.priority()) +
            FfiConverterOptionalString.INSTANCE.allocationSize(value.replyToMsg()) +
            FfiConverterBoolean.INSTANCE.allocationSize(value.ephemeral())
      );
  }

  @Override
  public void write(GroupSendOptions value, java.nio.ByteBuffer buf) {
      FfiConverterOptionalTypeMessagePriority.INSTANCE.write(value.priority(), buf);
      FfiConverterOptionalString.INSTANCE.write(value.replyToMsg(), buf);
      FfiConverterBoolean.INSTANCE.write(value.ephemeral(), buf);
  }
}
