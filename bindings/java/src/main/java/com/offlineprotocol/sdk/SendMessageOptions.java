package com.offlineprotocol.sdk;

public class SendMessageOptions {
    private MessagePriority priority;
    private java.lang.String replyToMsg;
    private ContentType contentType;
    private ReplyContext replyContext;
    private MediaMetadata mediaMetadata;
    private ForwardInfo forwardInfo;
    private java.lang.String appLabel;
    private boolean ephemeral;
    private java.lang.Long expiresAtMs;

    public SendMessageOptions(
        MessagePriority priority, 
        java.lang.String replyToMsg, 
        ContentType contentType, 
        ReplyContext replyContext, 
        MediaMetadata mediaMetadata, 
        ForwardInfo forwardInfo, 
        java.lang.String appLabel, 
        boolean ephemeral, 
        java.lang.Long expiresAtMs
    ) {
        
        this.priority = priority;
        
        this.replyToMsg = replyToMsg;
        
        this.contentType = contentType;
        
        this.replyContext = replyContext;
        
        this.mediaMetadata = mediaMetadata;
        
        this.forwardInfo = forwardInfo;
        
        this.appLabel = appLabel;
        
        this.ephemeral = ephemeral;
        
        this.expiresAtMs = expiresAtMs;
    }
    
    public MessagePriority priority() {
        return this.priority;
    }
    
    public java.lang.String replyToMsg() {
        return this.replyToMsg;
    }
    
    public ContentType contentType() {
        return this.contentType;
    }
    
    public ReplyContext replyContext() {
        return this.replyContext;
    }
    
    public MediaMetadata mediaMetadata() {
        return this.mediaMetadata;
    }
    
    public ForwardInfo forwardInfo() {
        return this.forwardInfo;
    }
    
    public java.lang.String appLabel() {
        return this.appLabel;
    }
    
    public boolean ephemeral() {
        return this.ephemeral;
    }
    
    public java.lang.Long expiresAtMs() {
        return this.expiresAtMs;
    }
    public void setPriority(MessagePriority priority) {
        this.priority = priority;
    }
    public void setReplyToMsg(java.lang.String replyToMsg) {
        this.replyToMsg = replyToMsg;
    }
    public void setContentType(ContentType contentType) {
        this.contentType = contentType;
    }
    public void setReplyContext(ReplyContext replyContext) {
        this.replyContext = replyContext;
    }
    public void setMediaMetadata(MediaMetadata mediaMetadata) {
        this.mediaMetadata = mediaMetadata;
    }
    public void setForwardInfo(ForwardInfo forwardInfo) {
        this.forwardInfo = forwardInfo;
    }
    public void setAppLabel(java.lang.String appLabel) {
        this.appLabel = appLabel;
    }
    public void setEphemeral(boolean ephemeral) {
        this.ephemeral = ephemeral;
    }
    public void setExpiresAtMs(java.lang.Long expiresAtMs) {
        this.expiresAtMs = expiresAtMs;
    }

    

    
    @Override
    public boolean equals(java.lang.Object _uniffiOther) {
        if (_uniffiOther instanceof SendMessageOptions) {
            SendMessageOptions _uniffiThat = (SendMessageOptions) _uniffiOther;
            return (
              java.util.Objects.equals(priority, _uniffiThat.priority) && 
              
              java.util.Objects.equals(replyToMsg, _uniffiThat.replyToMsg) && 
              
              java.util.Objects.equals(contentType, _uniffiThat.contentType) && 
              
              java.util.Objects.equals(replyContext, _uniffiThat.replyContext) && 
              
              java.util.Objects.equals(mediaMetadata, _uniffiThat.mediaMetadata) && 
              
              java.util.Objects.equals(forwardInfo, _uniffiThat.forwardInfo) && 
              
              java.util.Objects.equals(appLabel, _uniffiThat.appLabel) && 
              
              ephemeral == _uniffiThat.ephemeral && 
              
              java.util.Objects.equals(expiresAtMs, _uniffiThat.expiresAtMs)
              
            );
        };
        return false;
    }
    @Override
    public int hashCode() {
        int _uniffiHash = 17;
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(priority);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(replyToMsg);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(contentType);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(replyContext);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(mediaMetadata);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(forwardInfo);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(appLabel);
        _uniffiHash = 31 * _uniffiHash + java.lang.Boolean.hashCode(ephemeral);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(expiresAtMs);
        return _uniffiHash;
    }

    
    
    

}


