package spdx

import "testing"

func TestDetect_Common(t *testing.T) {
	cases := []struct {
		want string
		body string
	}{
		{"MIT", `MIT License

Copyright (c) 2025

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.`},

		{"Apache-2.0", `                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.`},

		{"BSD-3-Clause", `Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice
2. Redistributions in binary form must reproduce the above copyright notice
3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products`},

		{"AGPL-3.0", "GNU AFFERO GENERAL PUBLIC LICENSE\n  Version 3, 19 November 2007"},
		{"ISC", "Permission to use, copy, modify, and/or distribute this software for any purpose"},
		{"Unlicense", "This is free and unencumbered software released into the public domain."},
		{"", "this is just some text"},
	}
	for _, c := range cases {
		got := Detect([]byte(c.body))
		if got != c.want {
			t.Errorf("Detect: got %q, want %q for body=%.40q…", got, c.want, c.body)
		}
	}
}
