package com.offlineprotocol.sdk;

public class RealtimeEvent {
    private RealtimeEventKind kind;
    private java.lang.Byte key;
    private java.util.List<java.lang.Byte> data;
    private java.lang.String reason;

    public RealtimeEvent(
        RealtimeEventKind kind, 
        java.lang.Byte key, 
        java.util.List<java.lang.Byte> data, 
        java.lang.String reason
    ) {
        
        this.kind = kind;
        
        this.key = key;
        
        this.data = data;
        
        this.reason = reason;
    }
    
    public RealtimeEventKind kind() {
        return this.kind;
    }
    
    public java.lang.Byte key() {
        return this.key;
    }
    
    public java.util.List<java.lang.Byte> data() {
        return this.data;
    }
    
    public java.lang.String reason() {
        return this.reason;
    }
    public void setKind(RealtimeEventKind kind) {
        this.kind = kind;
    }
    public void setKey(java.lang.Byte key) {
        this.key = key;
    }
    public void setData(java.util.List<java.lang.Byte> data) {
        this.data = data;
    }
    public void setReason(java.lang.String reason) {
        this.reason = reason;
    }

    

    
    @Override
    public boolean equals(java.lang.Object _uniffiOther) {
        if (_uniffiOther instanceof RealtimeEvent) {
            RealtimeEvent _uniffiThat = (RealtimeEvent) _uniffiOther;
            return (
              java.util.Objects.equals(kind, _uniffiThat.kind) && 
              
              java.util.Objects.equals(key, _uniffiThat.key) && 
              
              java.util.Objects.equals(data, _uniffiThat.data) && 
              
              java.util.Objects.equals(reason, _uniffiThat.reason)
              
            );
        };
        return false;
    }
    @Override
    public int hashCode() {
        int _uniffiHash = 17;
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(kind);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(key);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(data);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(reason);
        return _uniffiHash;
    }

    
    
    

}


