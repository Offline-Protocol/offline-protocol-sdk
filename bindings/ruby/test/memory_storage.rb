# frozen_string_literal: true

# A thread-safe in-memory store, as a host writes one. It serves as either
# storage interface: both have these four methods and carry bytes as a binary
# String.
class MemoryStorage
  def initialize
    @entries = {}
    @lock = Mutex.new
  end

  def size
    @lock.synchronize { @entries.size }
  end

  def store(type, id, data)
    @lock.synchronize { @entries[[type, id]] = data.b }
  end

  def load(type, id)
    @lock.synchronize { @entries[[type, id]]&.b }
  end

  def delete(type, id)
    @lock.synchronize { @entries.delete([type, id]) }
  end

  def list_keys(type)
    @lock.synchronize { @entries.keys.select { |t, _| t == type }.map(&:last) }
  end
end
