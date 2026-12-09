package com.offlineprotocol.sdk;

public class GroupSendOptions {
    private MessagePriority priority;
    private java.lang.String replyToMsg;
    private boolean ephemeral;

    public GroupSendOptions(
        MessagePriority priority, 
        java.lang.String replyToMsg, 
        boolean ephemeral
    ) {
        
        this.priority = priority;
        
        this.replyToMsg = replyToMsg;
        
        this.ephemeral = ephemeral;
    }
    
    public MessagePriority priority() {
        return this.priority;
    }
    
    public java.lang.String replyToMsg() {
        return this.replyToMsg;
    }
    
    public boolean ephemeral() {
        return this.ephemeral;
    }
    public void setPriority(MessagePriority priority) {
        this.priority = priority;
    }
    public void setReplyToMsg(java.lang.String replyToMsg) {
        this.replyToMsg = replyToMsg;
    }
    public void setEphemeral(boolean ephemeral) {
        this.ephemeral = ephemeral;
    }

    

    
    @Override
    public boolean equals(java.lang.Object _uniffiOther) {
        if (_uniffiOther instanceof GroupSendOptions) {
            GroupSendOptions _uniffiThat = (GroupSendOptions) _uniffiOther;
            return (
              java.util.Objects.equals(priority, _uniffiThat.priority) && 
              
              java.util.Objects.equals(replyToMsg, _uniffiThat.replyToMsg) && 
              
              ephemeral == _uniffiThat.ephemeral
              
            );
        };
        return false;
    }
    @Override
    public int hashCode() {
        int _uniffiHash = 17;
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(priority);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(replyToMsg);
        _uniffiHash = 31 * _uniffiHash + java.lang.Boolean.hashCode(ephemeral);
        return _uniffiHash;
    }

    
    
    

}


