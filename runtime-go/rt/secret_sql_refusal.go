package rt

import "database/sql/driver"

// The Std.Crypto secret keys and protocol states print as redacted text, like
// a Secret, so pgx would bind that text as a SQL parameter (#535). Each one
// refuses, as Secret.Value does (secret.go).

func (SignSecretKey) Value() (driver.Value, error)     { return nil, errSecretSqlArg }
func (KxSecretKey) Value() (driver.Value, error)       { return nil, errSecretSqlArg }
func (KxHybridSecretKey) Value() (driver.Value, error) { return nil, errSecretSqlArg }
func (NoiseHandshake) Value() (driver.Value, error)    { return nil, errSecretSqlArg }
func (NoiseTransport) Value() (driver.Value, error)    { return nil, errSecretSqlArg }
func (CpaceState) Value() (driver.Value, error)        { return nil, errSecretSqlArg }
