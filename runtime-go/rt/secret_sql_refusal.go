package rt

import "database/sql/driver"

// The Std.Crypto secret keys and protocol states print as redacted text, like
// a Secret, so pgx would bind that text as a SQL parameter (#535). Each one
// refuses, as Secret.Value does (secret.go), with errKeySqlArg.

func (SignSecretKey) Value() (driver.Value, error)     { return nil, errKeySqlArg }
func (KxSecretKey) Value() (driver.Value, error)       { return nil, errKeySqlArg }
func (KxHybridSecretKey) Value() (driver.Value, error) { return nil, errKeySqlArg }
func (NoiseHandshake) Value() (driver.Value, error)    { return nil, errKeySqlArg }
func (NoiseTransport) Value() (driver.Value, error)    { return nil, errKeySqlArg }
func (CpaceState) Value() (driver.Value, error)        { return nil, errKeySqlArg }
