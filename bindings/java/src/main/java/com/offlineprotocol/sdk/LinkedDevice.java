package com.offlineprotocol.sdk;

public class LinkedDevice {
    private java.lang.String address;
    private java.lang.String name;
    private java.lang.Long lastActiveMs;
    private boolean thisDevice;

    public LinkedDevice(
        java.lang.String address, 
        java.lang.String name, 
        java.lang.Long lastActiveMs, 
        boolean thisDevice
    ) {
        
        this.address = address;
        
        this.name = name;
        
        this.lastActiveMs = lastActiveMs;
        
        this.thisDevice = thisDevice;
    }
    
    public java.lang.String address() {
        return this.address;
    }
    
    public java.lang.String name() {
        return this.name;
    }
    
    public java.lang.Long lastActiveMs() {
        return this.lastActiveMs;
    }
    
    public boolean thisDevice() {
        return this.thisDevice;
    }
    public void setAddress(java.lang.String address) {
        this.address = address;
    }
    public void setName(java.lang.String name) {
        this.name = name;
    }
    public void setLastActiveMs(java.lang.Long lastActiveMs) {
        this.lastActiveMs = lastActiveMs;
    }
    public void setThisDevice(boolean thisDevice) {
        this.thisDevice = thisDevice;
    }

    

    
    @Override
    public boolean equals(java.lang.Object _uniffiOther) {
        if (_uniffiOther instanceof LinkedDevice) {
            LinkedDevice _uniffiThat = (LinkedDevice) _uniffiOther;
            return (
              java.util.Objects.equals(address, _uniffiThat.address) && 
              
              java.util.Objects.equals(name, _uniffiThat.name) && 
              
              java.util.Objects.equals(lastActiveMs, _uniffiThat.lastActiveMs) && 
              
              thisDevice == _uniffiThat.thisDevice
              
            );
        };
        return false;
    }
    @Override
    public int hashCode() {
        int _uniffiHash = 17;
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(address);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(name);
        _uniffiHash = 31 * _uniffiHash + java.util.Objects.hashCode(lastActiveMs);
        _uniffiHash = 31 * _uniffiHash + java.lang.Boolean.hashCode(thisDevice);
        return _uniffiHash;
    }

    
    
    

}


